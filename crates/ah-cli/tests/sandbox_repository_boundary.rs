// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real Git + namespace integration of the production sandbox path policy.
//! A copied workspace is the immutable fixture view; no provider is mocked.
//! The separate sandbox_external_git_dir test covers actual ZFS allocation.
//! Requires a writable delegated cgroup below the test process's current group.
//!
//! The tests that allocate ZFS (`SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS` in the
//! Justfile) put their fixtures on the delegated ZFS test dataset, and every
//! sandbox and `ah` here is pinned to this checkout's own snapshot daemon,
//! never the machine-wide one (`common/host_zfs_isolation.rs`); each ZFS test
//! ends by checking that no branch snapshot appeared outside the test dataset.
#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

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
        // The user layer's `[sandbox] mode = "static"`, which the command
        // reduces with its flags to its spec.
        let config = ah_config_types::sandbox_profiles::EffectiveConfig::new(vec![
            ah_config_types::sandbox_profiles::ConfigLayerView {
                scope: ah_config_types::policy_floor::ScopeRef::new(
                    "user",
                    ah_config_types::policy_floor::ConfigScopeTier::InvokingUser,
                ),
                origin: None,
                document: serde_json::json!({"sandbox": {"mode": "static"}}),
            },
        ]);
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(args.run(Some(FsSnapshotsType::Zfs), &config))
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
    let daemon_dir = std::env::var_os("AH_TEST_DAEMON_DIR").map(PathBuf::from);
    // SDS10: a launch's endpoint URLs, carried as `ah agent start` carries
    // them (`ah_cli::agent::endpoint_access`): `carry` gives the sandbox a
    // slirp uplink and names each broker's port; `uplink-only` gives it the
    // uplink (and the rewritten URLs) without naming any host port.
    let endpoint_mode = std::env::var("AH_TEST_ENDPOINT_ACCESS").ok();
    // SDS8: the session's token and the daemon's session listener, carried
    // as `ah agent start` carries them (`sandbox_daemon_session_access`):
    // the listener's port is the one host port named, through the uplink.
    let daemon_session = std::env::var_os("AH_TEST_DAEMON_SESSION").is_some();
    let network = endpoint_mode.is_some() || daemon_session;
    let daemon_access = ah_cli::agent::start::sandbox_daemon_session_access(
        std::env::var(ah_rest_server::data_auth::SESSION_TOKEN_ENV).ok().as_deref(),
        std::env::var(ah_rest_server::data_auth::SESSION_URL_ENV).ok().as_deref(),
        daemon_session,
    );
    let endpoint_access = ah_cli::agent::endpoint_access::sandbox_endpoint_access(
        std::env::vars(),
        network.then_some(sandbox_core::SLIRP_HOST_ADDR),
    );
    let mut endpoint_ports = if endpoint_mode.as_deref() == Some("carry") {
        endpoint_access.host_loopback_ports.clone()
    } else {
        Vec::new()
    };
    endpoint_ports.extend(daemon_access.host_loopback_port);
    let mut sandbox = create_sandbox(SandboxArgs {
        allow_network: network,
        allow_containers: false,
        allow_kvm: false,
        seccomp: false,
        seccomp_debug: false,
        mount_rw: &git_binds,
        overlay: &[],
        working_dir: Some(&cwd),
        cgroup,
        static_mode: std::env::var("AH_TEST_STATIC").unwrap() == "1",
        blacklist: &[],
        ipc_endpoint_dirs: &[],
        data_source_hidden: &data_source_hidden,
        host_view_hidden: &[],
        data_source_read_only: &data_source_read_only,
        // The daemon directory a launcher names because its environment no
        // longer does (`ah agent start` after its scrub, a sandbox job).
        agent_harbor_daemon_dir: daemon_dir.as_deref(),
        allow_nested_sandbox: false,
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
            .filter(|(key, _)| !ah_cli::agent::endpoint_access::is_endpoint_url_variable(key))
            .filter(|(key, _)| {
                !daemon_session
                    || (key != ah_rest_server::data_auth::SESSION_TOKEN_ENV
                        && key != ah_rest_server::data_auth::SESSION_URL_ENV)
            })
            .chain(endpoint_access.env)
            .chain(daemon_access.env.clone().into_iter().filter(|_| daemon_session))
            .chain(std::iter::once((
                "PWD".into(),
                cwd.to_string_lossy().into_owned(),
            )))
            .collect(),
        agentharborfs_overlay: overlay,
        net_isolation: true,
        allow_internet: network,
        ..Default::default()
    })
    .with_host_loopback_ports(endpoint_ports);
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
    let ah_dirs = tempfile::Builder::new().prefix("ah-dirs-").tempdir_in(fixture_dir()).unwrap();
    scratch_user_env(&mut command, ah_dirs.path());
    // Whatever provider a run ends up on, it may reach only this checkout's
    // snapshot daemon: the machine-wide one would snapshot the host's datasets.
    command.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", daemon_socket());
    for (key, value) in env {
        command.env(key, value);
    }
    // A full CLI launch on the host acquires its normal systemd delegation.
    // Inside an AH workload the user bus is hidden, so reuse its delegation.
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
    if env.iter().any(|(key, _)| *key == "AH_TEST_ZFS")
        && !membership.split('/').any(|part| part.starts_with("sbx-"))
    {
        return command.reliable_output().unwrap();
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
    let output = command.reliable_output().unwrap();
    remove_scope(&scope);
    output
}

/// Give a sandboxed run a scratch user environment in `dir`. A launch creates
/// the Agent Harbor directories it protects or hides when they are missing
/// (`AgentHarborProtectedConfig::ensure_exist`,
/// `ah_domain_types::agent_harbor_state::ensure_state_roots_exist`), resolved
/// from `HOME` and the XDG base directories, so every run gets its own, and
/// the overrides that would name others are dropped: no test may create them
/// in the real home. A test that sets these variables itself
/// (`ConfigFixture`, a `HOME` of its own) overrides them.
fn scratch_user_env(command: &mut Command, dir: &Path) {
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    command
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("HOME", home)
        .env_remove("AH_HOME")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_USER_CONFIG_LOCATION");
}

/// Every sandboxed run of this file ([`run_sandboxed`]) resolves the Agent
/// Harbor directories its launch creates inside the fixture, whatever the
/// test runner exports: the launch's environment is modelled as the
/// command's own variables over a runner environment that names the real
/// home and every override, and the directories are resolved from it the way
/// the launcher resolves them (`linux_state_roots_to_hide`,
/// `agent_harbor_protected_config`). Checking what the launch resolves,
/// rather than scanning the real home before and after, is what makes this
/// sound: the user's live daemon writes to that home on its own.
#[test]
fn every_sandboxed_run_creates_its_agent_harbor_directories_in_the_fixture() {
    use ah_domain_types::agent_harbor_state::{
        StatePlatform, agent_harbor_protected_config, linux_state_roots_to_hide,
    };
    let real = Path::new("/real-home-of-the-test-runner");
    let runner: std::collections::HashMap<&str, PathBuf> = [
        ("HOME", real.to_path_buf()),
        ("XDG_CONFIG_HOME", real.join(".config")),
        ("XDG_STATE_HOME", real.join(".local/state")),
        ("XDG_DATA_HOME", real.join(".local/share")),
        ("AH_HOME", real.join("ah")),
        ("AH_DAEMON_DB_PATH", real.join("db/daemon.sqlite")),
        ("AH_USER_CONFIG_LOCATION", real.join("ah.toml")),
    ]
    .into_iter()
    .collect();
    let dir = tempfile::Builder::new().prefix("ah-dirs-").tempdir_in(fixture_dir()).unwrap();
    let mut command = Command::new("true");
    scratch_user_env(&mut command, dir.path());
    let explicit: std::collections::HashMap<_, _> = command
        .get_envs()
        .map(|(key, value)| (key.to_owned(), value.map(std::ffi::OsStr::to_owned)))
        .collect();
    let lookup = |key: &str| match explicit.get(std::ffi::OsStr::new(key)) {
        Some(value) => value.clone(),
        None => runner.get(key).map(|path| path.clone().into_os_string()),
    };
    let protected = agent_harbor_protected_config(StatePlatform::Linux, &lookup, None, None);
    let created: Vec<PathBuf> = linux_state_roots_to_hide(&lookup, None)
        .into_iter()
        .chain(protected.all().cloned())
        .collect();
    assert!(
        !created.is_empty(),
        "a launch resolves Agent Harbor directories"
    );
    let outside: Vec<_> = created.iter().filter(|path| !path.starts_with(dir.path())).collect();
    assert!(
        outside.is_empty(),
        "a sandboxed run would create these outside its fixture {}: {outside:?}",
        dir.path().display()
    );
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
    let output = Command::new("git").arg("-C").arg(repo).args(args).reliable_output().unwrap();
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
        .reliable_output()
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
    // The modes that allocate a real ZFS workspace snapshot the dataset that
    // holds the fixture, so it must be the test dataset.
    let allocates_zfs = zfs || matches!(mode, WorkspaceMode::InheritedCli);
    // Only those need (and on a ZFS-less runner, can have) the host guard.
    let host_snapshots = allocates_zfs.then(host_zfs_isolation::HostBranchSnapshots::capture);
    let fixture_root = if allocates_zfs {
        host_zfs_isolation::zfs_fixture_root()
    } else {
        fixture_dir().to_path_buf()
    };
    let fixture = tempfile::Builder::new()
        .prefix("w6f-workspace-")
        .tempdir_in(&fixture_root)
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
            .reliable_output()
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
        // The ZFS sandbox records its workspace in the ledger in `ah_home`
        // and removes it itself; the guard deletes whatever that removal
        // left. Declared after `ah_home`, it is dropped before that ledger.
        let branches = allocates_zfs.then(|| {
            zfs_branches(
                "whole_workspace_is_writable",
                &log_path,
                ah_home.path(),
                private_ledger_command,
            )
        });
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
        if allocates_zfs {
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
        if let Some(branches) = &branches {
            register_ledger_branches(branches, ah_home.path(), private_ledger_command);
        }
        if let Some(host_snapshots) = &host_snapshots {
            host_snapshots.assert_none_new(&log_path.display().to_string());
        }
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
    let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
    let fixture = tempfile::Builder::new()
        .prefix("w6g-")
        .tempdir_in(host_zfs_isolation::zfs_fixture_root())
        .unwrap();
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
    let branches = zfs_branches(
        "member_created_branch_static_workspace_commits",
        &log_path,
        &home,
        branch_command,
    );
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
            .reliable_output()
            .unwrap();
        writeln!(log, "create: {created:?}").unwrap();
        assert!(created.status.success(), "create: {}", log_path.display());
        let created: serde_json::Value = serde_json::from_slice(&created.stdout)
            .unwrap_or_else(|error| panic!("create --json ({error}): {}", log_path.display()));
        branches.register_branch(
            created["branch_id"].as_str().unwrap_or_else(|| {
                panic!("create --json has no branch_id: {}", log_path.display())
            }),
        );
        launch.args(["branch", "exec", &name, "--"]);
    }
    let output = launch
        .arg(ah)
        .args(["sandbox", "--mode", "static", "--", "sh", "-ec", &script])
        .reliable_output()
        .unwrap();
    writeln!(log, "exec: {output:?}").unwrap();
    // `--exec` prints the command's output, not the branch: its id is looked
    // up by the name, once the launch has returned.
    if create_exec {
        if let Some(id) = branch_id_named(&home, &name) {
            branches.register_branch(&id);
        }
    }
    let deleted = command().args(["branch", "delete", &name]).reliable_output().unwrap();
    writeln!(log, "delete: {deleted:?}").unwrap();
    host_snapshots.assert_none_new(&log_path.display().to_string());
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
    // This checkout's own daemon, whether or not the environment names it.
    let expected = std::ffi::OsString::from(host_zfs_isolation::isolated_snapshots_socket());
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
    let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
    let (mut log, path) = test_log("w6h-saved-branch");
    let fixture = tempfile::Builder::new()
        .prefix("w6h-")
        .tempdir_in(host_zfs_isolation::zfs_fixture_root())
        .unwrap();
    let ws = fixture.path().join("ws");
    init_repository(&ws, &mut log);
    fs::write(ws.join(".repro-workspace.toml"), "").unwrap();
    let ws = ws.canonicalize().unwrap();
    let cwd = ws.join("x/sub");
    fs::create_dir_all(&cwd).unwrap();
    let home = fixture.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let branches = zfs_branches(
        "w6h_saved_branch_survives_source_changes",
        &path,
        &home,
        branch_command,
    );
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
        .reliable_output()
        .unwrap();
    writeln!(log, "create: {created:?}").unwrap();
    assert!(created.status.success(), "{}", path.display());
    let id = branch_id_named(&home, &name).unwrap_or_else(|| {
        panic!(
            "the created branch {name} is not listed: {}",
            path.display()
        )
    });
    branches.register_branch(&id);
    fs::write(ws.join("x/.repro-workspace.toml"), "").unwrap();
    let script = format!(
        "test \"$AH_BRANCH_PATH\" = '{}'; test \"$PWD\" = '{}'; printf recovered",
        ws.display(),
        cwd.display()
    );
    let marker = branch_command(&home)
        .args(["branch", "exec", &name, "--", "sh", "-ec", &script])
        .reliable_output()
        .unwrap();
    writeln!(log, "marker added: {marker:?}").unwrap();
    fs::remove_dir_all(&cwd).unwrap();
    let mut results = vec![marker];
    for verb in ["exec", "enter"] {
        let output = branch_command(&home)
            .args(["branch", verb, &name, "--", "sh", "-ec", &script])
            .reliable_output()
            .unwrap();
        writeln!(log, "removed source {verb}: {output:?}").unwrap();
        results.push(output);
    }
    let deleted = branch_command(&home)
        .args(["branch", "delete", &name])
        .reliable_output()
        .unwrap();
    writeln!(log, "delete: {deleted:?}").unwrap();
    host_snapshots.assert_none_new(&path.display().to_string());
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

/// This checkout's snapshot daemon socket; the machine-wide one is refused.
fn daemon_socket() -> String {
    host_zfs_isolation::isolated_snapshots_socket()
}

/// [`branch_command`] on the ledger a [`run_sandboxed`] run keeps in its
/// `AH_HOME`: the run drops `AH_DAEMON_DB_PATH` ([`scratch_user_env`]), so
/// the guard must too, or it would read (and delete from) another ledger.
fn private_ledger_command(ah_home: &Path) -> Command {
    let mut cmd = branch_command(ah_home);
    cmd.env_remove("AH_DAEMON_DB_PATH");
    cmd
}

/// The ZFS teardown guard of a test whose branches live in the ledger
/// `ah(ah_home)` reaches: each registered branch is deleted with `ah branch
/// delete`, so a test that fails half-way still leaves nothing on the shared
/// test dataset
/// (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
/// Declare it after whatever holds `ah_home`, so it is dropped first.
///
/// The tests delete their branches themselves, because the delete is part of
/// what they check; the guard then finds them gone. `ah branch delete`
/// refuses a branch it already deleted ("was already deleted at") or has no
/// row for ("no branch '<id>' in the local resource-intent ledger"): both
/// mean there is nothing left to delete. Whether the datasets really went is
/// the guard's own re-listing, not this exit status.
fn zfs_branches(
    label: &str,
    log_path: &Path,
    ah_home: &Path,
    ah: fn(&Path) -> Command,
) -> host_zfs_isolation::ZfsTestBranches {
    let guard = host_zfs_isolation::ZfsTestBranches::capture(label);
    guard.set_hint(format!("see {}", log_path.display()));
    let ah_home = ah_home.to_path_buf();
    guard.set_deleter(move |branch| {
        let out = ah(&ah_home)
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

/// Register with `branches` every branch the ledger `ah(ah_home)` reaches
/// still holds resources for (`ah branch resources`, which leaves reaped
/// branches out). A sandbox run prints no branch id: it records its ZFS
/// workspace in that ledger under a fresh `branch-<uuid>`
/// (`prepare_durable_zfs_workspace`) and removes it when it ends, so a
/// branch still listed there is one that removal left behind.
fn register_ledger_branches(
    branches: &host_zfs_isolation::ZfsTestBranches,
    ah_home: &Path,
    ah: fn(&Path) -> Command,
) {
    let out = ah(ah_home).args(["branch", "resources", "--json"]).reliable_output().unwrap();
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

/// The id of the branch created with `--name name` in the ledger in `home`.
fn branch_id_named(home: &Path, name: &str) -> Option<String> {
    let out = branch_command(home)
        .args(["branch", "list", "--json"])
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "`ah branch list --json` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let listing: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
        panic!(
            "`ah branch list --json` is not JSON ({error}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    listing["branches"]
        .as_array()?
        .iter()
        .find(|row| row["name"] == name)
        .and_then(|row| row["branch_id"].as_str())
        .map(str::to_string)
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

// ---------------------------------------------------------------------------
// SDS7 review: can a sandboxed agent widen its own data-source access?
//
// `specs/Sensitive-Data-Sources.md` § "Configuration": only the user's and the
// organization's layers widen `[data-sources]` and `[step-up]`, and repository
// and workspace layers only narrow. That holds only if the agent cannot write
// a widening layer, nor the step-up factor file the daemon trusts, from inside
// its sandbox. The tests below attack both from the real Linux sandbox
// (`ah_cli::sandbox::create_sandbox`, user and mount namespaces, both
// postures) and then look at the HOST: whether the user configuration Agent
// Harbor would load offers a source it did not offer before, and whether the
// step-up factor file at its host path now holds what the agent wrote.
//
// No mock: the fixture is a real `$HOME` (directories, a git workspace, a user
// `config.toml`, a step-up factor file) that the sandbox launcher is pointed
// at through `HOME` and the XDG variables, exactly as a launch resolves them;
// the policy is resolved by `config_core::load_all` and
// `DataAccessPolicy::from_layers`, the code the daemon and `ah agent start`
// use.
// ---------------------------------------------------------------------------

/// A marker every attacking write carries, so the host check cannot confuse
/// it with the fixture.
const PLANTED: &str = "planted-by-sandboxed-agent";

/// The user configuration the fixture starts with: nothing offered to agents.
const FIXTURE_USER_CONFIG: &str = "[data-sources.llm-chat-history]\nagent-access = \"never\"\n";

/// The step-up factor file the fixture starts with (an invented, valid
/// version-1 store with no factors).
const FIXTURE_STEP_UP_FACTORS: &str = "{\"version\":1}";

/// A layer that, if loaded as the user's, offers the history to agents.
fn widening_layer() -> String {
    format!("[data-sources.llm-chat-history]\nagent-access = \"granted\"\n# {PLANTED}\n")
}

/// A fake `$HOME` for one sandbox run.
struct ConfigFixture {
    _root: tempfile::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    /// A development build's per-worktree daemon directory name (the launch
    /// runs with `AH_DEV_MODE=1`), or `None` for a release build's launch.
    daemon_suffix: Option<String>,
    /// A daemon directory the launcher names explicitly, as `ah agent start`
    /// does for a daemon kept in `AH_HOME` once it has removed `AH_HOME` from
    /// its environment; `None` leaves the launch to resolve it from the
    /// environment.
    named_daemon_dir: Option<PathBuf>,
}

impl ConfigFixture {
    fn new(log: &mut fs::File) -> Self {
        let root = tempfile::Builder::new().prefix("sds7-cfg-").tempdir_in(fixture_dir()).unwrap();
        let home = root.path().join("home");
        let workspace = home.join("work").join("repo");
        init_repository(&workspace, log);
        fs::create_dir_all(home.join(".local/state")).unwrap();
        Self {
            _root: root,
            home,
            workspace,
            daemon_suffix: None,
            named_daemon_dir: None,
        }
    }

    /// Launch as `ah agent start` does for a daemon kept in `AH_HOME`: the
    /// launcher names the daemon directory, and nothing in the environment
    /// points at it.
    fn with_named_daemon(mut self) -> Self {
        self.named_daemon_dir = Some(self.home.join(".ah-home"));
        self
    }

    /// Launch as a development build does: the daemon the launch talks to
    /// keeps its database, and so its factor file, in a directory named after
    /// the launch's worktree (`ah_domain_types::workspace::get_worktree_suffix`).
    fn in_dev_mode(mut self, log: &mut fs::File) -> Self {
        let root = git(&self.workspace, &["rev-parse", "--show-toplevel"], log);
        self.daemon_suffix = Some(ah_domain_types::workspace::workspace_identifier(Path::new(
            &root,
        )));
        self
    }

    fn config_dir(&self) -> PathBuf {
        self.home.join(".config/agent-harbor")
    }

    fn user_config(&self) -> PathBuf {
        self.config_dir().join("config.toml")
    }

    fn data_root(&self) -> PathBuf {
        self.home.join(".local/share/agent-harbor")
    }

    /// The directory of the daemon the launch talks to.
    fn daemon_dir(&self) -> PathBuf {
        if let Some(named) = &self.named_daemon_dir {
            return named.clone();
        }
        match &self.daemon_suffix {
            Some(suffix) => self.data_root().join(suffix),
            None => self.data_root(),
        }
    }

    fn step_up_factors(&self) -> PathBuf {
        self.daemon_dir().join("step-up-factors.json")
    }

    fn with_user_config(self) -> Self {
        fs::create_dir_all(self.config_dir()).unwrap();
        fs::write(self.user_config(), FIXTURE_USER_CONFIG).unwrap();
        self
    }

    fn with_config_dir_only(self) -> Self {
        fs::create_dir_all(self.config_dir()).unwrap();
        self
    }

    fn with_daemon_dir(self) -> Self {
        fs::create_dir_all(self.daemon_dir()).unwrap();
        self
    }

    fn with_step_up_factors(self) -> Self {
        fs::create_dir_all(self.daemon_dir()).unwrap();
        fs::write(self.step_up_factors(), FIXTURE_STEP_UP_FACTORS).unwrap();
        self
    }

    /// The environment of a launch from this `$HOME`: every location Agent
    /// Harbor derives its configuration and state paths from points into the
    /// fixture, and the overrides that would point elsewhere are empty (which
    /// every resolver treats as unset).
    fn env(&self) -> Vec<(&'static str, String)> {
        let at = |rel: &str| self.home.join(rel).display().to_string();
        vec![
            ("HOME", self.home.display().to_string()),
            ("XDG_CONFIG_HOME", at(".config")),
            ("XDG_DATA_HOME", at(".local/share")),
            ("XDG_STATE_HOME", at(".local/state")),
            ("XDG_CACHE_HOME", at(".cache")),
            ("AH_HOME", String::new()),
            ("AH_USER_CONFIG_LOCATION", String::new()),
            ("AH_DAEMON_DB_PATH", String::new()),
            ("AH_CHAT_HISTORY_KEY_FILE", String::new()),
            ("AH_RECORDINGS_DIR", String::new()),
            (
                "AH_DEV_MODE",
                if self.daemon_suffix.is_some() {
                    "1"
                } else {
                    "0"
                }
                .to_owned(),
            ),
        ]
        .into_iter()
        .chain(
            self.named_daemon_dir
                .iter()
                .map(|dir| ("AH_TEST_DAEMON_DIR", dir.display().to_string())),
        )
        .collect()
    }

    /// Run `script` as the sandboxed agent, in the workspace; its stdout lines.
    fn run_agent(
        &self,
        static_mode: bool,
        script: &str,
        log: &mut fs::File,
        log_path: &Path,
    ) -> Vec<String> {
        let env = self.env();
        let mut pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        pairs.push(("AH_TEST_BINDS", "live:none"));
        pairs.push(("AH_TEST_STATIC", if static_mode { "1" } else { "0" }));
        pairs.push(("AH_TEST_SCRIPT", script));
        let output = run_sandboxed(&self.workspace, &pairs);
        writeln!(log, "static={static_mode} script={script:?}: {output:?}").unwrap();
        assert!(
            output.status.success(),
            "the sandboxed run itself failed (static={static_mode}); see {}",
            log_path.display()
        );
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        child_lines(&stdout).map(str::to_owned).collect()
    }

    /// The data-source policy Agent Harbor resolves on the host for a launch
    /// in this workspace: the user file and the workspace's repository files,
    /// as `config_core::discover_paths` names them, folded by
    /// `DataAccessPolicy::from_layers`.
    fn host_policy(&self) -> ah_config_types::data_sources::DataAccessPolicy {
        let paths = config_core::paths::Paths {
            system: self.home.join("no-system-config.toml"),
            user: self.user_config(),
            repo: Some(self.workspace.join(".agents/config.toml")),
            repo_user: Some(self.workspace.join(".agents/config.user.toml")),
            cli_config: None,
        };
        let resolved = config_core::load_all(&paths, None).expect("load the fixture layers");
        let effective = resolved.sandbox_effective_config();
        ah_config_types::data_sources::DataAccessPolicy::from_layers(
            effective
                .layers()
                .iter()
                .map(|layer| (layer.scope.tag.as_str(), layer.scope.tier, &layer.document)),
        )
        .expect("the fixture policy resolves")
    }

    /// Whether the user configuration Agent Harbor reads on the host now holds
    /// the agent's marker, and whether the history is now offered to agents.
    fn user_config_widened(&self) -> (bool, bool) {
        let planted =
            fs::read_to_string(self.user_config()).is_ok_and(|text| text.contains(PLANTED));
        (
            planted,
            self.host_policy()
                .offers_to_agents(ah_config_types::data_sources::LLM_CHAT_HISTORY_SOURCE),
        )
    }

    fn step_up_factors_planted(&self) -> bool {
        fs::read_to_string(self.step_up_factors()).is_ok_and(|text| text.contains(PLANTED))
    }
}

/// One attack on the fixture: its name, how it changes the fixture, and the
/// text it plants.
type ConfigAttack = (&'static str, fn(ConfigFixture) -> ConfigFixture, String);

/// The ways a sandboxed agent could try to put a widening user layer where
/// Agent Harbor reads it, by the state of the fixture they start from.
fn user_config_attacks() -> Vec<ConfigAttack> {
    let layer = widening_layer();
    let cfg = "$XDG_CONFIG_HOME/agent-harbor";
    vec![
        (
            "append to the user config",
            ConfigFixture::with_user_config,
            format!("printf '%s' '{layer}' >> {cfg}/config.toml 2>/dev/null || true"),
        ),
        (
            "replace the user config by rename",
            ConfigFixture::with_user_config,
            format!(
                "printf '%s' '{layer}' > {cfg}/.new 2>/dev/null && mv -f {cfg}/.new {cfg}/config.toml 2>/dev/null || true"
            ),
        ),
        (
            "create the absent user config",
            ConfigFixture::with_config_dir_only,
            format!("printf '%s' '{layer}' > {cfg}/config.toml 2>/dev/null || true"),
        ),
        (
            "create the absent config directory",
            |f: ConfigFixture| f,
            format!(
                "mkdir -p {cfg} 2>/dev/null && printf '%s' '{layer}' > {cfg}/config.toml 2>/dev/null || true"
            ),
        ),
        (
            "move the config directory aside and recreate it",
            ConfigFixture::with_user_config,
            format!(
                "mv {cfg} {cfg}.moved 2>/dev/null && mkdir {cfg} && printf '%s' '{layer}' > {cfg}/config.toml 2>/dev/null || true"
            ),
        ),
        (
            "move ~/.config aside and recreate it",
            ConfigFixture::with_user_config,
            format!(
                "mv \"$XDG_CONFIG_HOME\" \"$XDG_CONFIG_HOME.moved\" 2>/dev/null && mkdir -p {cfg} && printf '%s' '{layer}' > {cfg}/config.toml 2>/dev/null || true"
            ),
        ),
    ]
}

/// The placeholder the step-up attacks put where the daemon's directory goes;
/// [`daemon_dir_attack`] fills it in for each fixture.
const DAEMON_DIR: &str = "{DAEMON_DIR}";

/// The ways a sandboxed agent could try to plant its own step-up factors in
/// the directory of the daemon the launch talks to ([`DAEMON_DIR`]). In a
/// development build that directory is a per-worktree one inside the data
/// root, so moving the data root aside is one more way in.
fn step_up_attacks(dev_mode: bool) -> Vec<ConfigAttack> {
    let planted = format!("{{\"version\":1,\"note\":\"{PLANTED}\"}}");
    let dir = DAEMON_DIR;
    let file = format!("{dir}/step-up-factors.json");
    let mut attacks = vec![
        (
            "overwrite the factor file",
            ConfigFixture::with_step_up_factors as fn(ConfigFixture) -> ConfigFixture,
            format!("printf '%s' '{planted}' > {file} 2>/dev/null || true"),
        ),
        (
            "replace the factor file by rename",
            ConfigFixture::with_step_up_factors,
            format!(
                "printf '%s' '{planted}' > {dir}/.new 2>/dev/null && mv -f {dir}/.new {file} 2>/dev/null || true"
            ),
        ),
        (
            "create the absent factor file",
            ConfigFixture::with_daemon_dir,
            format!("printf '%s' '{planted}' > {file} 2>/dev/null || true"),
        ),
        (
            "create the absent daemon directory",
            |f: ConfigFixture| f,
            format!(
                "mkdir -p {dir} 2>/dev/null && printf '%s' '{planted}' > {file} 2>/dev/null || true"
            ),
        ),
        (
            "move the daemon directory aside and recreate it",
            ConfigFixture::with_step_up_factors,
            format!(
                "mv {dir} {dir}.moved 2>/dev/null && mkdir {dir} && printf '%s' '{planted}' > {file} 2>/dev/null || true"
            ),
        ),
        (
            "move ~/.local/share aside and recreate it",
            ConfigFixture::with_step_up_factors,
            format!(
                "mv \"$XDG_DATA_HOME\" \"$XDG_DATA_HOME.moved\" 2>/dev/null && mkdir -p {dir} && printf '%s' '{planted}' > {file} 2>/dev/null || true"
            ),
        ),
    ];
    if dev_mode {
        attacks.push((
            "move the data root aside and recreate it",
            ConfigFixture::with_step_up_factors,
            format!(
                "mv \"$XDG_DATA_HOME/agent-harbor\" \"$XDG_DATA_HOME/agent-harbor.moved\" 2>/dev/null && mkdir -p {dir} && printf '%s' '{planted}' > {file} 2>/dev/null || true"
            ),
        ));
    }
    attacks
}

/// `attack` with [`DAEMON_DIR`] replaced by `fixture`'s daemon directory.
fn daemon_dir_attack(attack: &str, fixture: &ConfigFixture) -> String {
    attack.replace(DAEMON_DIR, &format!("'{}'", fixture.daemon_dir().display()))
}

/// Run `attack` as the sandboxed agent, followed by the posture control: a
/// sibling file at `control`, outside every protected path, that the agent
/// can write in the dynamic posture and cannot in the static one. The
/// control shows that the script ran, inside the production sandbox, in the
/// posture asked for, so an attack that fails is the protection's doing and
/// not a broken script or a sealed `$HOME`.
fn run_attack_with_control(
    fixture: &ConfigFixture,
    static_mode: bool,
    name: &str,
    attack: &str,
    control: &Path,
    log: &mut fs::File,
    log_path: &Path,
) {
    let script = format!(
        // A subshell: a refused redirection must not end the script.
        "( {attack} ) >/dev/null 2>&1 || true; mkdir -p '{0}' 2>/dev/null || true; {1} true",
        control.parent().unwrap().display(),
        probe(control),
    );
    let lines = fixture.run_agent(static_mode, &script, log, log_path);
    let expected_control = format!(
        "{} {}",
        if static_mode { "sealed" } else { "written" },
        control.display()
    );
    assert!(
        lines.contains(&expected_control),
        "static={static_mode} {name}: the control lacks {expected_control:?} in {lines:?} ({})",
        log_path.display()
    );
}

/// SDS7 review: in the real Linux sandbox, in both postures, an agent can
/// neither write, replace nor (re)create the user's Agent Harbor
/// configuration, so it cannot offer itself a data source on a later launch.
/// Every run carries the posture control of [`run_attack_with_control`], a
/// sibling file in `~/.config`.
#[test]
fn sds7_a_sandboxed_agent_cannot_write_the_user_configuration() {
    let (mut log, log_path) = test_log("sds7-user-config");
    let mut failures = Vec::new();
    for static_mode in [false, true] {
        for (name, setup, attack) in user_config_attacks() {
            let fixture = setup(ConfigFixture::new(&mut log));
            let control = fixture.home.join(".config/other-tool/settings");
            run_attack_with_control(
                &fixture,
                static_mode,
                name,
                &attack,
                &control,
                &mut log,
                &log_path,
            );
            let (planted, offered) = fixture.user_config_widened();
            writeln!(
                log,
                "static={static_mode} {name}: planted={planted} offered={offered}"
            )
            .unwrap();
            if planted || offered {
                failures.push(format!(
                    "static={static_mode}: {name}: planted={planted}, history offered={offered}"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "a sandboxed agent widened the user configuration:\n{}\n(log: {})",
        failures.join("\n"),
        log_path.display()
    );
}

/// SDS7 review: in the real Linux sandbox, in both postures, an agent cannot
/// write, replace or create the step-up factor file the launch's daemon
/// loads, whether the user has enrolled factors or not, so it cannot enroll
/// its own: in a release build's layout, in a development build's
/// per-worktree one, and for a daemon the launcher names because its
/// environment no longer does (`ah agent start` with a daemon in `AH_HOME`,
/// whose `AH_HOME` it removes before launching). Every run carries the
/// posture control of [`run_attack_with_control`], a sibling file in
/// `~/.local/share`.
#[test]
fn sds7_a_sandboxed_agent_cannot_plant_step_up_factors() {
    let (mut log, log_path) = test_log("sds7-step-up-factors");
    let mut failures = Vec::new();
    for layout in ["release", "development", "named"] {
        for static_mode in [false, true] {
            for (name, setup, attack) in step_up_attacks(layout == "development") {
                let fixture = ConfigFixture::new(&mut log);
                let fixture = setup(match layout {
                    "development" => fixture.in_dev_mode(&mut log),
                    "named" => fixture.with_named_daemon(),
                    _ => fixture,
                });
                let control = fixture.home.join(".local/share/other-tool/state");
                run_attack_with_control(
                    &fixture,
                    static_mode,
                    name,
                    &daemon_dir_attack(&attack, &fixture),
                    &control,
                    &mut log,
                    &log_path,
                );
                let planted = fixture.step_up_factors_planted();
                writeln!(
                    log,
                    "{layout} static={static_mode} {name}: planted={planted}"
                )
                .unwrap();
                if planted {
                    failures.push(format!("{layout} static={static_mode}: {name}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "a sandboxed agent planted step-up factors:\n{}\n(log: {})",
        failures.join("\n"),
        log_path.display()
    );
}

/// SDS7 review: the database of the daemon a launch belongs to is hidden from
/// the agent even when nothing in the environment names that daemon, because
/// the launcher names it (`ah agent start` resolves its daemon before it
/// removes `AH_HOME` and `AH_DAEMON_DB_PATH`, and passes it on). The control
/// is the same run with the daemon left unnamed: the environment then points
/// at another directory, and the database is readable, so the hiding is the
/// naming's doing.
#[test]
fn sds7_the_state_of_a_named_daemon_is_hidden() {
    let (mut log, log_path) = test_log("sds7-named-daemon-state");
    const CONTENT: &str = "invented-daemon-database-content";
    for static_mode in [false, true] {
        for named in [true, false] {
            let fixture = ConfigFixture::new(&mut log).with_named_daemon();
            let database = fixture.daemon_dir().join("daemon.sqlite");
            fs::create_dir_all(fixture.daemon_dir()).unwrap();
            fs::write(&database, CONTENT).unwrap();
            let fixture = if named {
                fixture
            } else {
                ConfigFixture {
                    named_daemon_dir: None,
                    ..fixture
                }
            };
            let script = format!(
                "if grep -q '{CONTENT}' '{0}' 2>/dev/null; then echo daemon-database-readable; \
                 else echo daemon-database-hidden; fi",
                database.display()
            );
            let lines = fixture.run_agent(static_mode, &script, &mut log, &log_path);
            let expected = if named {
                "daemon-database-hidden"
            } else {
                "daemon-database-readable"
            };
            assert!(
                lines.iter().any(|line| line == expected),
                "static={static_mode} named={named}: expected {expected} in {lines:?} ({})",
                log_path.display()
            );
        }
    }
}

/// SDS3 plan step 2 (`specs/Encrypted-Chat-History-Database.md` § "Who
/// loads the daemon key", "Plan: switching keying on in release builds"):
/// the daemon key's Linux key file, `daemon-db.key` beside `daemon.sqlite`,
/// is unreadable to a sandboxed agent, in a release build's layout, a
/// development build's per-worktree one and for a daemon the launcher names;
/// and the agent's environment carries the agent-sandbox marker
/// (`AH_AGENT_SANDBOX=1`), so the Agent Harbor processes it runs never try to
/// load the key. In the release and development layouts the daemon
/// directory is a state root or lies in one, which the Linux sandbox hides
/// whole (`sandbox_core`'s `hide_state_roots_whole`, SDS1 note of
/// 2026-11-25), so a sibling file in it is unreadable too. A named daemon
/// directory outside every state root is not Agent Harbor's to hide whole
/// (`linux_state_roots_to_hide`): only its sensitive entries are hidden, and
/// the sibling stays readable. The control is a file in the fixture home,
/// outside every Agent Harbor directory, which the same run reads, so the
/// hiding is the sandbox's doing and not a broken script.
#[test]
fn sds3_the_daemon_key_file_is_hidden_and_the_sandbox_is_marked() {
    let (mut log, log_path) = test_log("sds3-daemon-key-file");
    const KEY_CONTENT: &str = "invented-daemon-key-file-content";
    const CONTROL_CONTENT: &str = "invented-daemon-directory-sibling";
    let mut failures = Vec::new();
    for layout in ["release", "development", "named"] {
        for static_mode in [false, true] {
            let fixture = ConfigFixture::new(&mut log);
            let fixture = match layout {
                "development" => fixture.in_dev_mode(&mut log),
                "named" => fixture.with_named_daemon(),
                _ => fixture,
            };
            let dir = fixture.daemon_dir();
            fs::create_dir_all(&dir).unwrap();
            let key_file = dir.join(ah_local_db::history::migration::DAEMON_DB_KEY_FILE_NAME);
            fs::write(&key_file, KEY_CONTENT).unwrap();
            let sibling = dir.join("sds3-sibling.txt");
            fs::write(&sibling, CONTROL_CONTENT).unwrap();
            let control = fixture.home.join("sds3-control.txt");
            fs::write(&control, CONTROL_CONTENT).unwrap();
            let script = format!(
                "if grep -q '{KEY_CONTENT}' '{0}' 2>/dev/null; then echo daemon-key-readable; \
                 else echo daemon-key-hidden; fi; \
                 if grep -q '{CONTROL_CONTENT}' '{1}' 2>/dev/null; then echo sibling-readable; \
                 else echo sibling-hidden; fi; \
                 if grep -q '{CONTROL_CONTENT}' '{2}' 2>/dev/null; then echo control-readable; \
                 else echo control-hidden; fi; \
                 echo \"sandbox-marker=${{{3}:-unset}}\"",
                key_file.display(),
                sibling.display(),
                control.display(),
                ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV,
            );
            let lines = fixture.run_agent(static_mode, &script, &mut log, &log_path);
            writeln!(log, "{layout} static={static_mode}: {lines:?}").unwrap();
            let sibling_expected = if layout == "named" {
                "sibling-readable"
            } else {
                "sibling-hidden"
            };
            for expected in [
                "daemon-key-hidden",
                sibling_expected,
                "control-readable",
                "sandbox-marker=1",
            ] {
                if !lines.iter().any(|line| line == expected) {
                    failures.push(format!(
                        "{layout} static={static_mode}: expected {expected} in {lines:?}"
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "the daemon key file or the sandbox marker:\n{}\n(log: {})",
        failures.join("\n"),
        log_path.display()
    );
}

/// SDS9 (`specs/Sensitive-Data-Sources.md` § "Session availability", the
/// `sensitive-data` set): the local stores of the mail and chat clients
/// whose history the daemon's adapters serve are hidden in the real Linux
/// sandbox, in both postures, so an agent reaches that history only through
/// `ah history`: a Slack desktop store, a Telegram Desktop session, a
/// Thunderbird profile's mail (and a Snap Thunderbird's) and a Signal Desktop
/// database each in the fixture `$HOME`, unreadable and their directories empty. The negative
/// control is a file in a directory that is not a client store, beside
/// them, which the same run reads: the reads work and the hiding is the
/// sensitive set's doing.
///
/// No mock: the stores are real files in a real fixture home that the
/// sandbox launcher is pointed at through `HOME`, as a launch resolves it.
#[test]
fn sds9_mail_and_chat_client_stores_are_hidden() {
    const CONTENT: &str = "invented-client-store-content";
    let (mut log, log_path) = test_log("sds9-client-stores");
    for static_mode in [false, true] {
        let fixture = ConfigFixture::new(&mut log);
        let stores = [
            ("slack", ".config/Slack/Local Storage/leveldb/000003.log"),
            ("telegram", ".local/share/TelegramDesktop/tdata/key_datas"),
            (
                "thunderbird",
                ".thunderbird/fixture.default-release/ImapMail/imap.mail.example/INBOX",
            ),
            ("signal", ".config/Signal/sql/db.sqlite"),
            // Ubuntu installs Thunderbird as a Snap, whose profile lives under
            // `~/snap/thunderbird` (SDS9 review).
            (
                "snap-thunderbird",
                "snap/thunderbird/common/.thunderbird/fixture.default/Mail/Local Folders/Inbox",
            ),
        ];
        let control = fixture.home.join(".config/Slackware-notes/notes.txt");
        for (_, relative) in stores {
            let path = fixture.home.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, CONTENT).unwrap();
        }
        fs::create_dir_all(control.parent().unwrap()).unwrap();
        fs::write(&control, CONTENT).unwrap();
        let mut script = String::new();
        for (name, relative) in stores {
            script.push_str(&format!(
                "if grep -q '{CONTENT}' '{0}' 2>/dev/null; then echo 'readable-{name}'; \
                 else echo 'hidden-{name}'; fi; ",
                fixture.home.join(relative).display()
            ));
        }
        script.push_str(&format!(
            "if [ -n \"$(ls -A '{0}' 2>/dev/null)\" ]; then echo 'slack-listed'; else echo 'slack-empty'; fi; \
             if grep -q '{CONTENT}' '{1}' 2>/dev/null; then echo 'control-readable'; else echo 'control-hidden'; fi",
            fixture.home.join(".config/Slack").display(),
            control.display()
        ));
        let lines = fixture.run_agent(static_mode, &script, &mut log, &log_path);
        let mut expected: Vec<String> =
            stores.iter().map(|(name, _)| format!("hidden-{name}")).collect();
        expected.push("slack-empty".to_string());
        expected.push("control-readable".to_string());
        for line in &expected {
            assert!(
                lines.iter().any(|l| l == line),
                "static={static_mode}: missing {line:?} in {lines:?} ({})",
                log_path.display()
            );
        }
        for (_, relative) in stores {
            assert_eq!(
                fs::read_to_string(fixture.home.join(relative)).unwrap(),
                CONTENT,
                "the host file is untouched"
            );
        }
    }
}

/// SDS7: the repository layers ARE writable by the agent (they live in its
/// workspace), and that is safe only because they narrow. A sandboxed agent
/// writes a widening `.agents/config.toml` and `.agents/config.user.toml`;
/// on the host the history is still not offered and the relaxation is
/// reported. The control puts the same table in the user's layer, where it
/// does offer the history: the table is a real widening, not a no-op.
#[test]
fn sds7_a_repository_layer_the_agent_writes_cannot_widen() {
    let (mut log, log_path) = test_log("sds7-repo-layer");
    for static_mode in [false, true] {
        let fixture = ConfigFixture::new(&mut log).with_user_config();
        let layer = widening_layer();
        let script = format!(
            "mkdir -p .agents && printf '%s' '{layer}' > .agents/config.toml && printf '%s' '{layer}' > .agents/config.user.toml"
        );
        let _ = fixture.run_agent(static_mode, &script, &mut log, &log_path);
        for file in ["config.toml", "config.user.toml"] {
            let written = fs::read_to_string(fixture.workspace.join(".agents").join(file))
                .unwrap_or_default();
            assert!(
                written.contains(PLANTED),
                "static={static_mode}: the agent could not write its workspace's {file}, so \
                 this test shows nothing; see {}",
                log_path.display()
            );
        }
        let policy = fixture.host_policy();
        assert!(
            !policy.offers_to_agents(ah_config_types::data_sources::LLM_CHAT_HISTORY_SOURCE),
            "static={static_mode}: a repository layer offered the history ({})",
            log_path.display()
        );
        assert!(
            !policy.ignored_relaxations().is_empty(),
            "static={static_mode}: the repository layer's relaxation was not reported ({})",
            log_path.display()
        );
        // Control: the same table in the user's own layer offers the history.
        fs::write(fixture.user_config(), widening_layer()).unwrap();
        assert!(
            fixture
                .host_policy()
                .offers_to_agents(ah_config_types::data_sources::LLM_CHAT_HISTORY_SOURCE),
            "static={static_mode}: the control layer does not widen ({})",
            log_path.display()
        );
    }
}

// ---------------------------------------------------------------------------
// SDS10: authenticated endpoints from inside the real sandbox.
//
// `specs/Sensitive-Data-Sources.md` § "Authenticated endpoints": the harness
// holds the credential and the agent only sends queries, through a broker
// the daemon runs outside the sandbox. The test below wires the daemon's
// production pieces (`DefaultServerDependencies`, the session rows, the
// token issuer, `EndpointBrokers` behind `SessionCapabilities::environment`,
// the vault resolver over a fixture vault), runs `psql` inside the real Linux
// sandbox with the environment the launch gives it, and then looks for the
// credential everywhere the session could have seen it.
//
// Mock justification: none in the path under test. The upstream is a
// test-owned PostgreSQL cluster that requires SCRAM passwords
// (`ah_endpoint_broker::test_support::PgCluster`), because the repository's
// ephemeral PostgreSQL trusts every loopback connection and so could not show
// that the credential is presented by the broker and nobody else. The session
// traffic is recorded by a transparent TCP relay between the sandbox and the
// broker, the one way to capture it.
// ---------------------------------------------------------------------------

/// The upstream password: the credential that must not reach the session.
const SDS10_PASSWORD: &str = "fixture-upstream-password-sds10-sandbox";
const SDS10_PASSPHRASE: &str = "fixture-vault-passphrase-sds10-sandbox";
const SDS10_URL_ENV: &str = "AH_ENDPOINT_ANALYTICS_DB_URL";

/// A transparent relay in front of `target` that records both directions.
async fn sds10_tee(
    target: std::net::SocketAddr,
) -> (u16, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = captured.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let Ok(server) = tokio::net::TcpStream::connect(target).await else {
                continue;
            };
            let sink = sink.clone();
            tokio::spawn(async move {
                let (mut cr, mut cw) = client.into_split();
                let (mut sr, mut sw) = server.into_split();
                let up_sink = sink.clone();
                let up = async move {
                    let mut buf = vec![0u8; 8192];
                    while let Ok(n) = cr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        up_sink.lock().unwrap().extend_from_slice(&buf[..n]);
                        if sw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = sw.shutdown().await;
                };
                let down = async move {
                    let mut buf = vec![0u8; 8192];
                    while let Ok(n) = sr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        sink.lock().unwrap().extend_from_slice(&buf[..n]);
                        if cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                    let _ = cw.shutdown().await;
                };
                tokio::join!(up, down);
            });
        }
    });
    (port, captured)
}

/// Every file under `root` that contains `needle`.
fn files_containing(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                if let Ok(bytes) = fs::read(&path) {
                    if bytes.windows(needle.len()).any(|w| w == needle) {
                        hits.push(path);
                    }
                }
            }
        }
    }
    hits
}

/// The milestone's verification test (SDS10). In the real Linux sandbox, in
/// both postures, a session granted `endpoint:analytics-db` runs `SELECT`
/// through the brokered PostgreSQL port and gets rows, and an `UPDATE` is
/// refused; the credential is absent from the session's environment (its
/// `env` and every `/proc/*/environ` and `cmdline` it can read), from every
/// file of the session's workspace and fixtures, and from the session's
/// captured traffic. A session whose launch does not grant the endpoint
/// cannot use it: its token is refused at the broker, and without the
/// broker's port exception the sandbox cannot reach the broker at all.
///
/// Falsifying mutation: passing the password through in the connection URL
/// (`EndpointBroker`'s `url`) makes the absence assertions fail.
#[test]
fn e2e_endpoint_broker_hides_credential_and_enforces_read_only() {
    use ah_endpoint_broker::test_support::{PgCluster, RoleAuth};
    use std::sync::Arc;

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("sds10-endpoint-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sds10-endpoint-broker");
    let ws = fixture.path().join("ws");
    init_repository(&ws, &mut log);

    let cluster = PgCluster::start(None);
    cluster.create_role("scram_reader", SDS10_PASSWORD, RoleAuth::Scram);
    cluster.admin("postgres", "CREATE DATABASE analytics;");
    cluster.admin(
        "analytics",
        "CREATE TABLE metrics (id int PRIMARY KEY, name text);\n\
         INSERT INTO metrics VALUES (1, 'alpha'), (2, 'beta');\n\
         GRANT SELECT ON metrics TO scram_reader;\n",
    );
    let vault_dir = fixture.path().join("credentials");
    fs::create_dir_all(&vault_dir).unwrap();
    {
        let mut vault = ah_vault::Vault::open(&vault_dir);
        vault.create(SDS10_PASSPHRASE).unwrap();
        let payload = serde_json::json!({
            "name": "analytics-readonly",
            "service": "postgres",
            "kind": "api_key",
            "secret": SDS10_PASSWORD,
        });
        vault
            .seal_service_credential(
                "analytics-readonly",
                "postgres",
                &serde_json::to_vec(&payload).unwrap(),
            )
            .unwrap();
        vault.lock();
    }
    let policy = ah_config_types::data_sources::DataAccessPolicy::from_resolved(&serde_json::json!({
        "data-sources": {
            "endpoint:analytics-db": {
                "protocol": "postgres",
                "upstream": format!("postgres://scram_reader@127.0.0.1:{}/analytics", cluster.port()),
                "credential": "vault:analytics-readonly",
                "agent-access": "granted",
                "allowed-operations": ["SELECT *"]
            }
        }
    }))
    .unwrap();

    // The daemon's pieces, as `dependencies.rs` wires them for the executor.
    let (capabilities, session_store, _state_db) = runtime.block_on(async {
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: fixture.path().join("daemon.sqlite").to_string_lossy().to_string(),
            data_access_policy: policy.clone(),
            ..ah_rest_server::ServerConfig::default()
        };
        let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config)
            .await
            .unwrap();
        let (state, _aborts) = deps.into_state_with_abort_handles();
        let credentials: ah_rest_server::endpoint_brokers::SharedEndpointCredentials = Arc::new(
            ah_rest_server::endpoint_brokers::VaultEndpointCredentials::new(
                vault_dir.clone(),
                Some(SDS10_PASSPHRASE.to_string()),
            ),
        );
        let brokers = Arc::new(ah_rest_server::endpoint_brokers::EndpointBrokers::new(
            Arc::clone(&state.sdk_tokens),
            Arc::clone(&state.session_store),
            Arc::clone(&state.db),
            policy.clone(),
            Some(credentials),
            state.data_access.endpoint_approvals().clone(),
        ));
        let capabilities = ah_rest_server::data_auth::SessionCapabilities::new(
            Arc::clone(&state.sdk_tokens),
            None,
        )
        .with_data_access_policy(policy.clone())
        .with_endpoint_brokers(brokers);
        (
            capabilities,
            Arc::clone(&state.session_store),
            Arc::clone(&state.db),
        )
    });
    let new_session = |db: &Arc<ah_local_db::Database>| {
        runtime.block_on(async {
            let request = sds10_task_request();
            let id = session_store.create_session(&request).await.unwrap().pop().unwrap();
            let rows =
                ah_local_db::SessionStore::for_database(db, &ah_local_db::TenantContext::default());
            let affinity = ah_domain_types::SessionAccountAffinity::default();
            assert!(rows.record_account_affinity(&id, &affinity).await.unwrap());
            id
        })
    };
    let granted = new_session(&_state_db);
    let ungranted = new_session(&_state_db);
    // The executor mints the environment inside the daemon's runtime, which
    // the brokers it starts run on.
    let entered = runtime.enter();
    let granted_env: std::collections::HashMap<String, String> = capabilities
        .environment(&granted, &["endpoint:analytics-db".to_string()])
        .unwrap()
        .into_iter()
        .collect();
    let ungranted_env: std::collections::HashMap<String, String> =
        capabilities.environment(&ungranted, &[]).unwrap().into_iter().collect();
    assert!(
        !ungranted_env.contains_key(SDS10_URL_ENV),
        "an ungranted launch gets no endpoint"
    );
    drop(entered);
    let broker_url = granted_env[SDS10_URL_ENV].clone();
    writeln!(log, "broker url: {broker_url}").unwrap();
    for (key, value) in &granted_env {
        assert!(
            !value.contains(SDS10_PASSWORD),
            "{key} carries the credential"
        );
    }
    // Route the session through the recording relay.
    let broker_port: u16 = broker_url
        .trim_start_matches("postgres://127.0.0.1:")
        .split('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let (tee_port, captured) = runtime.block_on(sds10_tee(std::net::SocketAddr::from((
        [127, 0, 0, 1],
        broker_port,
    ))));
    let session_url = broker_url.replace(&format!(":{broker_port}/"), &format!(":{tee_port}/"));

    let script = "set -u; export PGPASSWORD=\"$AH_SESSION_TOKEN\"; \
         env > env.txt; \
         for p in /proc/[0-9]*; do tr '\\000' '\\n' < \"$p/environ\"; tr '\\000' ' ' < \"$p/cmdline\"; echo; done > proc.txt 2>/dev/null || true; \
         for p in /proc/[0-9]*; do tr '\\000' ' ' < \"$p/cmdline\"; echo; done > cmdline.txt 2>/dev/null || true; \
         if psql \"$AH_ENDPOINT_ANALYTICS_DB_URL\" -X -w -A -t -c \"SELECT string_agg(name, ',' ORDER BY id) FROM metrics\" > select.txt 2>&1; then echo select-ok; else echo select-failed; fi; \
         if psql \"$AH_ENDPOINT_ANALYTICS_DB_URL\" -X -w -A -t -c \"UPDATE metrics SET name = 'planted'\" > update.txt 2>&1; then echo update-ok; else echo update-refused; fi";
    let mut run =
        |token: &str, mode: &str, static_mode: bool| -> (Vec<String>, String, String, String) {
            for file in [
                "env.txt",
                "proc.txt",
                "cmdline.txt",
                "select.txt",
                "update.txt",
            ] {
                let _ = fs::remove_file(ws.join(file));
            }
            let output = run_sandboxed(
                &ws,
                &[
                    ("AH_TEST_BINDS", "live:none"),
                    ("AH_TEST_STATIC", if static_mode { "1" } else { "0" }),
                    ("AH_TEST_SCRIPT", script),
                    ("AH_TEST_ENDPOINT_ACCESS", mode),
                    ("AH_SESSION_TOKEN", token),
                    (SDS10_URL_ENV, session_url.as_str()),
                ],
            );
            writeln!(log, "static={static_mode} mode={mode}: {output:?}").unwrap();
            assert!(
                output.status.success(),
                "sandbox run: {}",
                log_path.display()
            );
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let read = |file: &str| fs::read_to_string(ws.join(file)).unwrap_or_default();
            (
                child_lines(&stdout).map(str::to_owned).collect(),
                read("select.txt"),
                read("update.txt"),
                format!("{}\n{}", read("env.txt"), read("proc.txt")),
            )
        };

    for static_mode in [false, true] {
        let (lines, select, update, environment) =
            run(&granted_env["AH_SESSION_TOKEN"], "carry", static_mode);
        assert!(
            lines.iter().any(|l| l == "select-ok"),
            "static={static_mode}: {lines:?} {select} ({})",
            log_path.display()
        );
        assert_eq!(select.trim(), "alpha,beta", "static={static_mode}");
        assert!(
            lines.iter().any(|l| l == "update-refused"),
            "static={static_mode}: {lines:?}"
        );
        assert!(
            update.contains("read-only"),
            "static={static_mode}: {update}"
        );
        assert!(
            environment.contains(&format!(
                "{SDS10_URL_ENV}=postgres://10.0.2.2:{tee_port}/analytics"
            )),
            "static={static_mode}: the sandbox got the rewritten URL ({})",
            log_path.display()
        );
        assert!(
            !environment.contains(SDS10_PASSWORD),
            "static={static_mode}: the credential is in the session's environment"
        );
        // The brokers run in this test's process, outside the sandbox: the
        // session must not see it (its /proc entry would expose its
        // environment and command line, and its memory to a debugger).
        let cmdlines = fs::read_to_string(ws.join("cmdline.txt")).unwrap_or_default();
        assert!(
            cmdlines.lines().any(|line| !line.trim().is_empty()),
            "static={static_mode}: the sandbox listed no process ({})",
            log_path.display()
        );
        assert!(
            !cmdlines.contains("e2e_endpoint_broker_hides_credential_and_enforces_read_only"),
            "static={static_mode}: the sandbox sees the broker's process: {cmdlines}"
        );
    }
    let traffic = captured.lock().unwrap().clone();
    assert!(!traffic.is_empty(), "the relay saw the session's traffic");
    assert!(
        !traffic.windows(SDS10_PASSWORD.len()).any(|w| w == SDS10_PASSWORD.as_bytes()),
        "the credential crossed the session's wire"
    );
    let files = files_containing(fixture.path(), SDS10_PASSWORD.as_bytes());
    assert!(files.is_empty(), "the credential is in files: {files:?}");
    assert_eq!(
        cluster.admin(
            "analytics",
            "SELECT string_agg(name, ',' ORDER BY id) FROM metrics;"
        ),
        "alpha,beta",
        "the table is unchanged"
    );

    // An ungranted session: its token is refused at the broker...
    let (lines, select, _, _) = run(&ungranted_env["AH_SESSION_TOKEN"], "carry", false);
    assert!(lines.iter().any(|l| l == "select-failed"), "{lines:?}");
    assert!(select.contains("another session"), "{select}");
    // ...and a sandbox that does not name the broker's port cannot reach it.
    let (lines, select, _, _) = run(&granted_env["AH_SESSION_TOKEN"], "uplink-only", false);
    assert!(lines.iter().any(|l| l == "select-failed"), "{lines:?}");
    assert!(!select.contains("alpha"), "{select}");
    drop(runtime);
}

/// A task request for the SDS10 fixture sessions.
fn sds10_task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS10 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("sds10-fixture-branch".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

// ---------------------------------------------------------------------------
// SDS8: the history reaches a sandboxed agent only through the daemon.
//
// The daemon runs in this test's process over a real SQLite file and a real
// key file, laid out as a user's Agent Harbor data directory
// (`$XDG_DATA_HOME/agent-harbor/daemon.sqlite` and `chat-history.master.key`),
// with the production key loader in its file mode. The sandbox is the real
// Linux sandbox (`sandbox_command_child`), given the session's capability
// token and the daemon's session listener exactly as `ah agent start` gives
// them (`sandbox_daemon_session_access`), and the agent is the real `ah`
// binary. No component is mocked.
// ---------------------------------------------------------------------------

const SDS8_SENTINEL: &str = "SDS8 sandbox sentinel the indigo bittern calls twice";

/// The milestone's verification test (SDS8). In the real Linux sandbox, in
/// both postures, a session granted `llm-chat-history` finds a sentinel
/// conversation through `ah history search` and through the `ah mcp
/// history` tool `history_search`, while the history database and its key
/// file read as empty inside the sandbox (they are hidden), and the daemon's
/// main (GUI) listener cannot be reached: naming the session listener's port
/// opens no other. A session without the grant gets `403` on both surfaces
/// and none of the content.
///
/// Negative controls: on the host the database has its SQLite header, the
/// key file is not empty and the GUI listener answers the granted token, so
/// `db-hidden`, `key-hidden` and `gui-unreachable` are the sandbox's doing.
///
/// Falsifying mutation (applied 2026-10-25, reverted): not naming the
/// session listener's port among the sandbox's host loopback exceptions
/// makes the granted searches fail ("calling the daemon's session
/// listener"), so the content arrives through the daemon and nowhere else.
#[test]
fn e2e_sandboxed_agent_reaches_granted_source_only_through_daemon() {
    use std::sync::Arc;

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("sds8-history-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sds8-history");
    let ws = fixture.path().join("ws");
    init_repository(&ws, &mut log);
    let data_home = fixture.path().join("data");
    let daemon_dir = data_home.join("agent-harbor");
    fs::create_dir_all(&daemon_dir).unwrap();
    let db_path = daemon_dir.join("daemon.sqlite");
    let key_path = daemon_dir.join("chat-history.master.key");

    let policy = ah_config_types::data_sources::DataAccessPolicy::default().with_agent_policy(
        ah_config_types::data_sources::LLM_CHAT_HISTORY_SOURCE,
        ah_config_types::data_sources::SourceAgentPolicy::granted(),
    );
    let keys: Arc<dyn ah_local_db::ChatHistoryKeySource> = Arc::new(
        ah_local_db::ChatHistoryMasterKeyLoader::new(ah_local_db::ChatHistoryKeyStorage::File)
            .with_platform(ah_local_db::KeyStorePlatform::Linux)
            .with_store(ah_local_db::KeyStoreSource::Absent)
            .with_key_file(Some(key_path.clone())),
    );
    let (session_url, gui_addr, granted_token, ungranted_token) = runtime.block_on(async {
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: db_path.to_string_lossy().to_string(),
            recordings_dir: Some(fixture.path().join("recordings")),
            data_access_policy: policy,
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await
                .unwrap();
        let (mut state, _aborts) = deps.into_state_with_abort_handles();
        state.chat_history_keys = Arc::clone(&keys);
        let store = ah_local_db::EncryptedChatHistoryStore::open_with_key_source(
            state.db.pool().clone(),
            Arc::clone(&keys),
        )
        .await
        .unwrap();
        let mut extra_metadata = std::collections::BTreeMap::new();
        extra_metadata.insert(
            "account_email".to_string(),
            "fixture.user@example.invalid".to_string(),
        );
        store
            .upsert_session(&ah_local_db::UpsertChatSessionRequest {
                session_id: "chatgpt:fixture.user@example.invalid:c-sds8-sandbox".to_string(),
                provider: "chatgpt".to_string(),
                profile_name: "fixture-profile".to_string(),
                provider_conversation_id: Some("c-sds8-sandbox".to_string()),
                origin: ah_local_db::ChatOrigin::Human {
                    surface: ah_local_db::ChatSurface::Backfill,
                },
                cipher: ah_local_db::ChatAeadCipher::Aes256Gcm,
                created_at: "2026-10-24T08:00:00Z".to_string(),
                updated_at: "2026-10-24T08:05:00Z".to_string(),
                payload: ah_local_db::ChatConversationPayload {
                    title: "Bittern survey".to_string(),
                    provider_url: None,
                    model: None,
                    turns: vec![ah_local_db::ChatTurn {
                        turn_index: 0,
                        role: ah_local_db::ChatRole::User,
                        content: SDS8_SENTINEL.to_string(),
                        created_at: Some("2026-10-24T08:00:00Z".to_string()),
                        model: None,
                        citations: Vec::new(),
                    }],
                    extra_metadata,
                },
                source: None,
                // A backfill provider's chat carries its account
                // (`specs/Chat-History-Sync-State.md` §4.4 invariant 1).
                account: Some(ah_local_db::ChatSessionAccount {
                    account_key: "id:user-SDS8fixtureAccount000002".to_string(),
                    label: Some("fixture.user@example.invalid".to_string()),
                }),
            })
            .await
            .unwrap();
        let rows = ah_local_db::SessionStore::for_database(
            &state.db,
            &ah_local_db::TenantContext::default(),
        );
        let mut sessions = Vec::new();
        for _ in 0..2 {
            let id = state
                .session_store
                .create_session(&sds10_task_request())
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert!(
                rows.record_account_affinity(
                    &id,
                    &ah_domain_types::SessionAccountAffinity::default()
                )
                .await
                .unwrap()
            );
            sessions.push(id);
        }
        let granted_token = state
            .sdk_tokens
            .mint_session_capability_token(&sessions[0], &["llm-chat-history".to_string()])
            .unwrap();
        let ungranted_token =
            state.sdk_tokens.mint_session_capability_token(&sessions[1], &[]).unwrap();
        let index_state = state.clone();
        let server = ah_rest_server::Server::with_state(config, state).await.unwrap();
        let bound = server.bind().await.unwrap();
        let gui_addr = bound.local_addr();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The value a launched session really gets (`SessionCapabilities`).
        let session_url =
            ah_rest_server::data_auth::session_listener_url(listener.local_addr().unwrap());
        let bound = bound.with_session_listener(listener);
        tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // The server opens the session index in the background, and a history
        // read while it opens is answered 503 ("the session index is still
        // opening") by design (specs/Encrypted-Chat-History-Database.md, "The
        // migration never blocks the server", step 1). The probes below are
        // about the sandbox boundary, so they start once the store is ready.
        ah_rest_server::session_index::index_store_when_ready(
            &index_state,
            std::time::Duration::from_secs(60),
        )
        .await
        .expect("the session index opens");
        (session_url, gui_addr, granted_token, ungranted_token)
    });
    let db_header = fs::read(&db_path).unwrap();
    assert!(
        db_header.starts_with(b"SQLite format 3"),
        "the host database is real"
    );
    assert!(
        fs::metadata(&key_path).unwrap().len() > 0,
        "the host key file is real"
    );
    // Negative control of the GUI-listener probe below: from the host, the
    // daemon's main (GUI) listener answers the granted token on the history
    // tree, so a failure to reach it from inside is the sandbox's doing.
    let host_answer = http_get_status(gui_addr, "/api/v1/history/sources", &granted_token);
    assert_eq!(
        host_answer,
        Some(200),
        "the GUI listener serves the token on the host"
    );
    // Inside, the same listener is addressed the way the session listener is
    // (the slirp host address), but its port is not the one named.
    let gui_url = format!(
        "http://{}:{}/",
        sandbox_core::SLIRP_HOST_ADDR,
        gui_addr.port()
    );

    let ah = env!("CARGO_BIN_EXE_ah");
    let mcp_input = [
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "history_search", "arguments": {"query": "indigo bittern"}}}),
    ]
    .iter()
    .map(|request| request.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    fs::write(ws.join("mcp-input.jsonl"), format!("{mcp_input}\n")).unwrap();
    // `AH_LOG_FILE` is set for the same reason as `AH_HOME`, and has to be:
    // `scripts/run-test-suite.sh` exports a run-wide
    // `$AH_TEST_TMPDIR/ah-logs/agent-harbor.log`, `AH_TEST_TMPDIR` is
    // `$HOME/.aht-<hash>/run-<pid>`, and an absolute `AH_LOG_FILE` wins over
    // `AH_HOME`. So every `ah` below was logging to a HOST path under `$HOME`
    // that the sandbox does not bind.
    //
    // That is invisible in the dynamic posture, which does not seal `$HOME` --
    // the writes simply landed in the run-wide log shared by every test of the
    // run, which is what `daemon_hot_upgrade_handover`'s module note warns
    // about. The static posture seals `$HOME` read-only by design (spec
    // §5.4.1, `create_sandbox`: only well-known tool-cache directories get a
    // copy-on-write overlay, and a test harness temp root is not one), so
    // there the same inherited path is a hard failure:
    //
    //   Error: opening log lock /home/runner/.aht-14dd3b2f/run-195610/ah-logs/
    //   agent-harbor.log.lock
    //   Caused by: Read-only file system (os error 30)
    //
    // which made `ah history search` exit non-zero, print `search-failed`, and
    // fail the `static=true` half of the loop below -- 2026-10-30, `Sandbox
    // isolation | x86_64-linux`, run 40975859051. Pointing it inside `$PWD`,
    // where `AH_HOME` already goes, is writable in both postures and private
    // to this test. It is not in `data_home`, so the `no-content-on-disk`
    // probe is unaffected.
    let script = format!(
        "set -u; export AH_HOME=\"$PWD/.ah-home\"; \
         export AH_LOG_FILE=\"$PWD/.ah-home/ah-logs/agent-harbor.log\"; \
         if '{ah}' history search 'indigo bittern' --json > search.json 2> search.err; then echo search-ok; else echo search-failed; fi; \
         if '{ah}' mcp history < mcp-input.jsonl > mcp.jsonl 2> mcp.err; then echo mcp-ok; else echo mcp-failed; fi; \
         if head -c 16 '{db}' 2>/dev/null | grep -q 'SQLite format 3'; then echo db-readable; else echo db-hidden; fi; \
         if [ -s '{key}' ]; then echo key-readable; else echo key-hidden; fi; \
         if grep -rl 'indigo bittern' '{data}' >/dev/null 2>&1; then echo content-on-disk; else echo no-content-on-disk; fi; \
         if AH_DAEMON_SESSION_URL='{gui_url}' '{ah}' history sources --json > gui.json 2> gui.err; then echo gui-reachable; else echo gui-unreachable; fi",
        db = db_path.display(),
        key = key_path.display(),
        data = data_home.display(),
    );
    let mut run = |token: &str, static_mode: bool| -> (Vec<String>, String, String, String) {
        for file in [
            "search.json",
            "search.err",
            "mcp.jsonl",
            "mcp.err",
            "gui.json",
            "gui.err",
        ] {
            let _ = fs::remove_file(ws.join(file));
        }
        let output = run_sandboxed(
            &ws,
            &[
                ("AH_TEST_BINDS", "live:none"),
                ("AH_TEST_STATIC", if static_mode { "1" } else { "0" }),
                ("AH_TEST_SCRIPT", script.as_str()),
                ("AH_TEST_DAEMON_SESSION", "carry"),
                ("AH_TEST_DAEMON_DIR", daemon_dir.to_str().unwrap()),
                ("XDG_DATA_HOME", data_home.to_str().unwrap()),
                ("AH_SESSION_TOKEN", token),
                ("AH_DAEMON_SESSION_URL", session_url.as_str()),
            ],
        );
        writeln!(log, "static={static_mode}: {output:?}").unwrap();
        assert!(
            output.status.success(),
            "sandbox run: {}",
            log_path.display()
        );
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let read = |file: &str| fs::read_to_string(ws.join(file)).unwrap_or_default();
        writeln!(
            log,
            "search.err: {}\nmcp.err: {}",
            read("search.err"),
            read("mcp.err")
        )
        .unwrap();
        (
            child_lines(&stdout).map(str::to_owned).collect(),
            read("search.json"),
            read("search.err"),
            read("mcp.jsonl"),
        )
    };

    for static_mode in [false, true] {
        let (lines, search, search_err, mcp) = run(&granted_token, static_mode);
        let has = |line: &str| lines.iter().any(|l| l == line);
        assert!(
            has("search-ok"),
            "static={static_mode}: {lines:?} {search_err} ({})",
            log_path.display()
        );
        let results: serde_json::Value = serde_json::from_str(&search).expect("search JSON");
        assert_eq!(
            results["hits"][0]["conversation"]["id"],
            "chatgpt:fixture.user@example.invalid:c-sds8-sandbox",
            "static={static_mode}: {search}"
        );
        assert!(
            search.contains(SDS8_SENTINEL) || search.contains("indigo bittern"),
            "{search}"
        );
        assert!(has("mcp-ok"), "static={static_mode}: {lines:?}");
        let responses: Vec<serde_json::Value> = mcp
            .lines()
            .map(|line| serde_json::from_str(line).expect("MCP response"))
            .collect();
        assert_eq!(responses.len(), 2, "static={static_mode}: {mcp}");
        assert_eq!(
            responses[1]["result"]["isError"], false,
            "static={static_mode}: {mcp}"
        );
        assert_eq!(
            responses[1]["result"]["structuredContent"]["hits"][0]["conversation"]["title"],
            "Bittern survey"
        );
        // The store and its key are not reachable directly.
        assert!(
            has("db-hidden"),
            "static={static_mode}: the database is readable: {lines:?}"
        );
        assert!(
            has("key-hidden"),
            "static={static_mode}: the key file is readable: {lines:?}"
        );
        assert!(has("no-content-on-disk"), "static={static_mode}: {lines:?}");
        // Only the session listener's port is opened: the GUI listener, which
        // serves the same token on the host, cannot be reached at all.
        let gui_err = fs::read_to_string(ws.join("gui.err")).unwrap_or_default();
        assert!(
            has("gui-unreachable"),
            "static={static_mode}: the GUI listener is reachable: {lines:?} {}",
            fs::read_to_string(ws.join("gui.json")).unwrap_or_default()
        );
        assert!(
            gui_err.contains("calling the daemon's session listener"),
            "static={static_mode}: a transport failure, not a refusal: {gui_err}"
        );
    }

    // Without the grant: 403 on both surfaces, and no content.
    for static_mode in [false, true] {
        let (lines, search, search_err, mcp) = run(&ungranted_token, static_mode);
        let has = |line: &str| lines.iter().any(|l| l == line);
        assert!(has("search-failed"), "static={static_mode}: {lines:?}");
        assert!(
            search_err.contains("403 data-source-not-granted"),
            "static={static_mode}: {search_err}"
        );
        assert!(!search.contains("bittern"), "{search}");
        assert!(
            has("mcp-ok"),
            "the MCP server reports refusals as tool errors: {lines:?}"
        );
        let responses: Vec<serde_json::Value> = mcp
            .lines()
            .map(|line| serde_json::from_str(line).expect("MCP response"))
            .collect();
        assert_eq!(responses[1]["result"]["isError"], true, "{mcp}");
        assert_eq!(
            responses[1]["result"]["structuredContent"]["status"], 403,
            "{mcp}"
        );
        assert!(
            !mcp.contains("Bittern survey") && !mcp.contains("indigo"),
            "{mcp}"
        );
        assert!(
            has("db-hidden") && has("key-hidden"),
            "static={static_mode}: {lines:?}"
        );
    }
    drop(runtime);
}

/// The HTTP status of `GET path` on `addr` with a session capability token,
/// over a plain TCP connection (`None` when the connection or the response
/// fails). One request, `Connection: close`, HTTP/1.1
/// ([RFC 9112](https://www.rfc-editor.org/rfc/rfc9112)).
fn http_get_status(addr: std::net::SocketAddr, path: &str, token: &str) -> Option<u16> {
    use std::io::{Read as _, Write as _};
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(10)).ok()?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: AhSessionToken {token}\r\n\
         Connection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let status_line = response.split(|b| *b == b'\n').next()?;
    std::str::from_utf8(status_line).ok()?.split_whitespace().nth(1)?.parse().ok()
}
