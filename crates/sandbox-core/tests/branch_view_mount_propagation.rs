// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A path-preserving branch view must follow the host's unmounts.
//!
//! Issue: `issues/2026-11-23-a-branch-view-captures-the-zfs-test-trees-mounts-
//! and-the-exact-cleanup-then-refuses-an-empty-test-tree-it-cannot-destroy.org`.
//! `ah branch exec` runs its command in a
//! [`MountNamespaceScope::PathPreservingViewOnly`] namespace. On creation the
//! kernel copies the host's shared mounts into it as *slaves*, so a later
//! host unmount reaches the view. `sandbox-core` then made `/` recursively
//! **private**, which cut that link: every mount the host had when the view
//! started stayed mounted in the view for as long as the command ran. On a CI
//! host that held the ZFS test tree mounted in a long-lived agent session, so
//! every `zfs destroy` of it answered EBUSY.
//!
//! Recursive *slave* keeps what the private tree was there for -- the view's
//! own binds still never propagate out to the host -- while letting host
//! unmounts in. This test pins both halves.
//!
//! "The host" is played by an unprivileged user + mount namespace: the test
//! re-executes itself inside one (as `unshare -U -r -m` would), where it is
//! root and can mount. There it makes a scratch directory a shared mount,
//! mounts a tmpfs under it, starts the branch view, and once the view is
//! running unmounts the tmpfs and asks the view whether it still has it. The
//! repository is a host mount too, which the host also unmounts while the view
//! runs: the view's bind over it must survive that, so the running command
//! keeps its branch. The view's command reports whether the bind is in place,
//! and the host checks that the bind did not leak out to it.
//!
//! A host that cannot create unprivileged user namespaces records a tracked
//! skip. The full output of the re-executed run goes to a unique log under
//! `target/test-logs/sandbox-core/`; a failure names it.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::ffi::CString;
use std::fs::File;
use std::io::Write as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::mount::{MsFlags, mount, umount};
use nix::sched::{CloneFlags, unshare};
use sandbox_core::namespaces::NamespaceConfig;
use sandbox_core::{AgentHarborFsOverlayConfig, MountNamespaceScope, ProcessConfig, Sandbox};

const TEST_NAME: &str = "branch_view_receives_host_unmount_and_keeps_its_binds_private";
/// Set in the re-executed copy: the scratch directory it plays the host in.
const HOST_ROLE_ENV: &str = "AH_TEST_BRANCH_VIEW_HOST_ROLE_DIR";
const READY_TIMEOUT: Duration = Duration::from_secs(60);

#[test]
fn branch_view_receives_host_unmount_and_keeps_its_binds_private() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if let Some(dir) = std::env::var_os(HOST_ROLE_ENV) {
        play_host(Path::new(&dir));
        return;
    }

    let scratch = host_scratch_dir();
    let log_path = log_path();
    let log = File::create(&log_path).expect("create test log");

    let uid_map = format!("0 {} 1", nix::unistd::getuid().as_raw());
    let gid_map = format!("0 {} 1", nix::unistd::getgid().as_raw());
    let mut command =
        std::process::Command::new(std::env::current_exe().expect("current test binary"));
    command
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads", "1"])
        .env(HOST_ROLE_ENV, scratch.path())
        .stdout(log.try_clone().expect("clone log handle"))
        .stderr(log);
    let maps = IdMapWrites::new(&uid_map, &gid_map);
    // SAFETY: the closure runs in the forked child before exec and performs
    // only unshare(2) and open/write/close on paths and buffers prepared
    // before the fork; it does not allocate.
    unsafe {
        command.pre_exec(move || {
            unshare(CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS)
                .map_err(std::io::Error::from)?;
            maps.write()
        });
    }

    let status = match command.status() {
        Ok(status) => status,
        Err(error) => {
            let reason = format!(
                "host cannot create an unprivileged user + mount namespace to play the host \
                 in: {error}"
            );
            let _ = writeln!(std::io::stderr().lock(), "skipping {TEST_NAME}: {reason}");
            ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
            return;
        }
    };
    let size = std::fs::metadata(&log_path).map_or(0, |m| m.len());
    let output = std::fs::read_to_string(&log_path).unwrap_or_default();
    let verdict = output
        .lines()
        .filter(|l| l.starts_with("VERDICT: "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        status.success(),
        "the branch view did not behave as required ({status}):\n{verdict}\nfull output in {} \
         ({size} bytes)",
        log_path.display()
    );
}

/// The re-executed side: root in its own user + mount namespace, standing in
/// for the host.
fn play_host(dir: &Path) {
    let shared = dir.join("shared");
    let held = shared.join("held");
    let repo = shared.join("repo");
    let branch = shared.join("branch");
    let ready = shared.join("ready");
    let go = shared.join("go");
    let result = shared.join("result");
    for d in [&shared, &held, &repo, &branch] {
        std::fs::create_dir_all(d).expect("create host directories");
    }
    std::fs::write(branch.join("branch-marker"), "branch").expect("write branch marker");

    // A shared mount, as `/` is on a systemd host, with a tmpfs below it that
    // joins its peer group: the stand-in for the ZFS test dataset.
    mount(
        Some(&shared),
        &shared,
        None::<&str>,
        MsFlags::MS_BIND,
        None::<&str>,
    )
    .expect("bind the scratch directory onto itself");
    mount(
        None::<&str>,
        &shared,
        None::<&str>,
        MsFlags::MS_SHARED,
        None::<&str>,
    )
    .expect("make the scratch mount shared");
    mount(
        Some("tmpfs"),
        &held,
        Some("tmpfs"),
        MsFlags::empty(),
        Some("size=1m"),
    )
    .expect("mount the tmpfs the view will capture");
    mount(
        None::<&str>,
        &held,
        None::<&str>,
        MsFlags::MS_SHARED,
        None::<&str>,
    )
    .expect("make the captured tmpfs shared");
    // The repository as a mount of its own, as the source dataset is: the view
    // binds over it, and the host unmounts it below the running view.
    mount(
        Some("tmpfs"),
        &repo,
        Some("tmpfs"),
        MsFlags::empty(),
        Some("size=1m"),
    )
    .expect("mount the tmpfs standing in for the repository's dataset");
    assert!(
        mounted_at(
            &std::fs::read_to_string("/proc/self/mountinfo").unwrap(),
            &held
        ),
        "setup: the tmpfs is not mounted on the host side"
    );

    // The view's command: say it is running, wait for the host to unmount,
    // then report what it sees.
    let script = format!(
        "touch '{ready}'; \
         while [ ! -e '{go}' ]; do sleep 0.05; done; \
         if grep -q ' {held} ' /proc/self/mountinfo; then h=present; else h=absent; fi; \
         if [ -e '{repo}/branch-marker' ]; then b=bound; else b=unbound; fi; \
         printf 'held=%s\\nbind=%s\\n' \"$h\" \"$b\" > '{result}'",
        ready = ready.display(),
        go = go.display(),
        held = held.display(),
        repo = repo.display(),
        result = result.display(),
    );
    let view = std::thread::spawn({
        let repo = repo.clone();
        let branch = branch.clone();
        move || run_branch_view(&repo, &branch, &script)
    });

    let deadline = Instant::now() + READY_TIMEOUT;
    while !ready.exists() {
        if view.is_finished() || Instant::now() > deadline {
            let outcome = view.join();
            panic!("VERDICT: the branch view never started its command: {outcome:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // Half one: the view's bind stays inside the view.
    let host_mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let bind_leaked =
        mount_count_at(&host_mounts, &repo) != 1 || repo.join("branch-marker").exists();

    // Half two: the host's unmount reaches the view, and an unmount of the
    // mount the view binds over leaves the view's bind in place.
    umount(&held).expect("unmount the captured tmpfs on the host side");
    umount(&repo).expect("unmount the repository's tmpfs on the host side");
    std::fs::write(&go, "").expect("signal the view");
    let status = view.join().expect("branch view thread");
    let _ = writeln!(
        std::io::stdout().lock(),
        "branch view exited with {status:?}"
    );
    let report = std::fs::read_to_string(&result).unwrap_or_default();
    let _ = writeln!(std::io::stdout().lock(), "view report:\n{report}");

    let mut failures = Vec::new();
    if bind_leaked {
        failures.push(format!(
            "the branch view's bind over {} propagated out to the host",
            repo.display()
        ));
    }
    if !report.contains("bind=bound") {
        failures.push(format!(
            "the branch view did not keep its bind over {} once the host unmounted the \
             repository's mount (report: {report:?})",
            repo.display()
        ));
    }
    if report.contains("held=present") {
        failures.push(format!(
            "the host unmounted {} but the branch view still has it mounted: the view's mount \
             tree is private, not a slave of the host's",
            held.display()
        ));
    } else if !report.contains("held=absent") {
        failures.push(format!("the branch view produced no report: {report:?}"));
    }
    for failure in &failures {
        let _ = writeln!(std::io::stdout().lock(), "VERDICT: {failure}");
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

/// Start the command the way `ah branch exec` does
/// (`crates/ah-cli/src/branch_context.rs` `run_in_bound_view`): user + mount
/// namespace, single-uid identity map, the branch copy bound over the
/// repository, [`MountNamespaceScope::PathPreservingViewOnly`].
fn run_branch_view(repo: &Path, branch: &Path, script: &str) -> Result<String, String> {
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: false,
        uts_ns: false,
        ipc_ns: false,
        net_ns: false,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let process_config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script.to_string()],
        working_dir: Some(repo.display().to_string()),
        env: Vec::new(),
        tmpfs_size: None,
        net_isolation: false,
        allow_internet: true,
        agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
            fuse_mount_path: branch.display().to_string(),
            branch_view_path: branch.display().to_string(),
            branch_id: Some("mount-propagation-test".to_string()),
            bind_target: Some(repo.display().to_string()),
            carried_host_paths: Vec::new(),
        }),
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: true,
        init_files: Vec::new(),
        egress_allowlist_ips: Vec::new(),
        egress_allowlist_hosts: Vec::new(),
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(async {
        let mut sandbox = Sandbox::with_namespace_config(namespace_config)
            .with_process_config(process_config)
            .with_mount_namespace_scope(MountNamespaceScope::PathPreservingViewOnly);
        sandbox
            .exec_process_status()
            .await
            .map(|status| format!("{status}"))
            .map_err(|e| format!("branch view failed: {e}"))
    })
}

/// Whether `/proc/<pid>/mountinfo` content has a mount at exactly `path`.
fn mounted_at(mountinfo: &str, path: &Path) -> bool {
    mount_count_at(mountinfo, path) > 0
}

/// How many mounts `/proc/<pid>/mountinfo` content has at exactly `path`.
fn mount_count_at(mountinfo: &str, path: &Path) -> usize {
    let wanted = path.to_string_lossy();
    mountinfo
        .lines()
        .filter(|line| line.split_whitespace().nth(4) == Some(wanted.as_ref()))
        .count()
}

/// The id-map writes a freshly unshared child makes for itself, prepared
/// before the fork so the child does not allocate.
struct IdMapWrites {
    files: [(CString, Vec<u8>); 3],
}

impl IdMapWrites {
    fn new(uid_map: &str, gid_map: &str) -> Self {
        Self {
            files: [
                (c"/proc/self/setgroups".to_owned(), b"deny".to_vec()),
                (
                    c"/proc/self/uid_map".to_owned(),
                    uid_map.as_bytes().to_vec(),
                ),
                (
                    c"/proc/self/gid_map".to_owned(),
                    gid_map.as_bytes().to_vec(),
                ),
            ],
        }
    }

    fn write(&self) -> std::io::Result<()> {
        use nix::libc;
        for (path, content) in &self.files {
            // SAFETY: a NUL-terminated path and a live buffer of the given length.
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let written = unsafe { libc::write(fd, content.as_ptr().cast(), content.len()) };
            let error = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            if written != content.len() as isize {
                return Err(error);
            }
        }
        Ok(())
    }
}

/// A scratch directory under the target dir, writable by the test user.
fn host_scratch_dir() -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("create target tmp dir");
    tempfile::TempDir::new_in(base).expect("create host scratch dir")
}

fn log_path() -> PathBuf {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/sandbox-core");
    std::fs::create_dir_all(&directory).expect("create test log directory");
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    directory.join(format!(
        "{TEST_NAME}-{}-{timestamp}.log",
        std::process::id()
    ))
}
