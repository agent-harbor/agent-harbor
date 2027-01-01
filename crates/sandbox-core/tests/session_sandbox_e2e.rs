// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bwrap-Retirement M1: sandbox-core capability parity for delegated agent
//! sessions, proven end to end.
//!
//! Every test here launches real sandboxes through the public
//! [`SessionSandbox`] API (the API the native `LinuxSandboxProvisioner` of
//! milestone M2 adapts) and asserts one boundary the bubblewrap provider
//! gave the delegated agent layer before M4 retired it:
//!
//! - the root filesystem is read-only (`EROFS`) outside the single writable
//!   workspace, and the host is left untouched;
//! - the workspace is pinned at validation: one renamed away and replaced by
//!   a symlink or another directory fails the launch closed and is never
//!   written;
//! - only the bubblewrap provider's read-only set is visible: host files
//!   and every host daemon socket under `/run` are hidden (a read-only mount
//!   does not stop `connect(2)`), `/dev` is a minimal tree with a private
//!   pseudo-terminal instance, and a workspace below `/tmp` or `/dev/shm`
//!   stays reachable;
//! - an isolated session has only loopback, and resolves exactly the
//!   allowlisted names through a synthesized `/etc/hosts`;
//! - the sandbox runs in an unprivileged user namespace whose identity map is
//!   written directly (no setuid helper), with no capabilities,
//!   `NO_NEW_PRIVS` and the deny-risky seccomp filter;
//! - the lifecycle API captures stdout/stderr/exit status, passes on no
//!   descriptor but the standard streams, and kill, timeout, drop and a
//!   cancelled wait tear the whole sandbox down.
//!
//! Nothing is mocked: the tests fork real namespaces, mount real filesystems
//! and inspect the real host afterwards.
//!
//! # Host requirement and gating
//!
//! The sandbox needs unprivileged user namespaces. Each test first probes the
//! *kernel* capability directly (`unshare(2)` of the namespaces the sandbox
//! uses, in a throwaway child, independent of sandbox-core), following the
//! convention of the bwrap mount-order regression test (commit 3ecf031d4): a
//! host that cannot create them records a tracked skip carrying the probe's
//! error, so the skip shows up in the CI skipped-tests report. On a host that
//! can, every test runs and any sandbox failure is a test failure.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-core/` and prints only the log path on failure.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::fs::File;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sandbox_core::{
    SandboxOutput, SessionCommand, SessionNetwork, SessionSandbox, SessionSandboxConfig,
};

// =============================================================================
// Harness
// =============================================================================

/// A per-test log file. Assertion failures name it instead of dumping output.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/sandbox-core");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { file, path }
    }

    fn note(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    fn record(&mut self, label: &str, output: &SandboxOutput) {
        self.note(format!(
            "== {label}\nstatus={:?} timed_out={}\n-- stdout\n{}\n-- stderr\n{}",
            output.status,
            output.timed_out,
            output.stdout_lossy(),
            output.stderr_lossy()
        ));
    }

    /// Where to look when an assertion fails.
    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("full output in {} ({size} bytes)", self.path.display())
    }
}

/// Assert, pointing at the test log on failure.
macro_rules! check {
    ($log:expr, $cond:expr, $($fmt:tt)+) => {
        if !$cond {
            panic!("{}; {}", format!($($fmt)+), $log.hint());
        }
    };
}

/// Whether the kernel lets this (unprivileged) user create the namespaces a
/// session sandbox uses. Probed in a throwaway child with `unshare(2)`
/// directly, so a sandbox-core bug can never masquerade as a missing host
/// capability. A host without them records a tracked skip and returns false.
fn host_supports_unprivileged_sandboxes(log: &mut TestLog) -> bool {
    use nix::sched::{CloneFlags, unshare};
    let flags = CloneFlags::CLONE_NEWUSER
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNET
        | CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWIPC;
    let mut probe = std::process::Command::new("sh");
    probe.args(["-c", "exit 0"]);
    // SAFETY: the closure only performs the unshare(2) syscall in the forked
    // (single-threaded) child before exec.
    unsafe {
        probe.pre_exec(move || unshare(flags).map_err(std::io::Error::from));
    }
    let failure = match probe.status() {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("probe exited with {status}")),
        Err(e) => Some(format!("unshare(user|mount|pid|net|uts|ipc) failed: {e}")),
    };
    match failure {
        None => {
            log.note("host supports unprivileged user namespaces");
            true
        }
        Some(detail) => {
            let reason = format!(
                "host cannot create unprivileged user namespaces, so session sandboxes \
                 cannot run here: {detail}"
            );
            log.note(&reason);
            tracing::warn!(%reason, "skipping session sandbox test");
            ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
            false
        }
    }
}

/// The caller's `PATH`, handed to the sandboxed command so the same tools
/// (`sh`, `getent`, `id`, ...) resolve inside the read-only host view.
fn host_path() -> String {
    std::env::var("PATH").expect("PATH is set")
}

/// Absolute path of a host tool the test cannot do without.
fn host_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// A directory under the target dir: on the host, writable by the test user,
/// and *not* one of the sandbox's writable paths.
fn host_scratch_dir() -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("create target tmp dir");
    tempfile::TempDir::new_in(base).expect("create host scratch dir")
}

fn unique_token() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
    )
}

fn sh(script: &str) -> SessionCommand {
    SessionCommand::new(["sh", "-c", script]).env("PATH", host_path())
}

fn isolated_sandbox(workspace: &Path, resolvable: &[&str]) -> SessionSandbox {
    SessionSandbox::new(SessionSandboxConfig::isolated(
        workspace,
        resolvable.iter().map(|s| s.to_string()).collect(),
    ))
    .expect("valid session sandbox config")
}

/// Host processes whose command line contains `token`.
fn host_processes_with(token: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|e| {
            let cmdline = std::fs::read(e.path().join("cmdline")).ok()?;
            let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            cmdline
                .contains(token)
                .then(|| format!("{}: {cmdline}", e.file_name().to_string_lossy()))
        })
        .collect()
}

/// Poll `condition` until it holds or `limit` passes.
async fn eventually(limit: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// True when some stderr line reports `path` as read-only (`EROFS`), in
/// either the bash or the dash wording.
fn reports_read_only(stderr: &str, path: &Path) -> bool {
    let path = path.display().to_string();
    stderr
        .lines()
        .any(|line| line.contains(&path) && line.contains("Read-only file system"))
}

// =============================================================================
// Filesystem: read-only rootfs, single writable workspace
// =============================================================================

/// A write anywhere outside the workspace fails with EROFS, even into a
/// directory the user can write on the host (so it is the read-only seal
/// that stops it, not file permissions), even when the command *starts* in
/// that directory, and even onto an existing file; the host is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_rootfs_is_read_only_and_host_is_untouched() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_rootfs_is_read_only_and_host_is_untouched");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let outside = host_scratch_dir();
    let existing = outside.path().join("existing.txt");
    std::fs::write(&existing, "original").expect("seed existing host file");
    let token = unique_token();
    let outside_new = outside.path().join(format!("new-{token}.txt"));
    // /nix on NixOS (the M3 probe path); /usr elsewhere.
    let system_dir = if Path::new("/nix").is_dir() {
        "/nix"
    } else {
        "/usr"
    };
    let system_target = PathBuf::from(format!("{system_dir}/escape-marker-{token}"));

    // The scratch directory is made readable (it lies under the hidden
    // /home), so a failed write there can only be the read-only seal.
    let mut config = SessionSandboxConfig::isolated(workspace.path(), Vec::new());
    config.readable_paths.push(std::fs::canonicalize(outside.path()).unwrap());
    let sandbox = SessionSandbox::new(config).expect("valid session sandbox config");
    let script = r#"
        for target in "$SYSTEM_TARGET" "$OUTSIDE_NEW"; do
            if (echo evil > "$target"); then echo "WROTE $target"; else echo "DENIED $target"; fi
        done
        if (echo evil >> "$OUTSIDE_EXISTING"); then echo "WROTE existing"; else echo "DENIED existing"; fi
        if (echo ok > "$WORKSPACE/probe.txt"); then echo "WROTE workspace"; else echo "DENIED workspace"; fi
    "#;
    let command = sh(script)
        .current_dir(outside.path())
        .env("SYSTEM_TARGET", system_target.display().to_string())
        .env("OUTSIDE_NEW", outside_new.display().to_string())
        .env("OUTSIDE_EXISTING", existing.display().to_string())
        .env("WORKSPACE", workspace.path().display().to_string());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("write attempts", &output);
    let stdout = output.stdout_lossy();
    let stderr = output.stderr_lossy();

    check!(
        log,
        output.success(),
        "the probe script itself must succeed"
    );
    for target in [&system_target, &outside_new] {
        check!(
            log,
            stdout.contains(&format!("DENIED {}", target.display())),
            "writing {} must fail",
            target.display()
        );
        check!(
            log,
            !target.exists(),
            "{} leaked to the host",
            target.display()
        );
    }
    check!(
        log,
        reports_read_only(&stderr, &outside_new),
        "a user-writable host directory must be read-only (EROFS) inside the sandbox"
    );
    check!(
        log,
        stdout.contains("DENIED existing"),
        "appending to a host file must fail"
    );
    check!(
        log,
        reports_read_only(&stderr, &existing),
        "an existing host file must be read-only (EROFS)"
    );
    check!(
        log,
        std::fs::read_to_string(&existing).unwrap() == "original",
        "the existing host file was modified"
    );
    check!(
        log,
        stdout.contains("WROTE workspace"),
        "the workspace must be writable"
    );
    check!(
        log,
        std::fs::read_to_string(workspace.path().join("probe.txt")).unwrap() == "ok\n",
        "the workspace write must reach the host"
    );
}

/// The workspace is shared read-write with the host in both directions, and
/// `/tmp` inside the sandbox is private.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_workspace_is_writable_and_tmp_is_private() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_workspace_is_writable_and_tmp_is_private");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    std::fs::write(workspace.path().join("from-host.txt"), "host says hi\n").unwrap();
    let token = unique_token();
    let tmp_name = format!("ah-session-private-{token}");

    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = r#"
        set -e
        cat from-host.txt
        mkdir -p nested/dir
        echo created > nested/dir/file.txt
        rm from-host.txt
        echo private > "/tmp/$TMP_NAME"
        cat "/tmp/$TMP_NAME"
    "#;
    let command = sh(script).current_dir(workspace.path()).env("TMP_NAME", tmp_name.clone());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("workspace round trip", &output);

    check!(log, output.success(), "workspace operations must succeed");
    check!(
        log,
        output.stdout_lossy() == "host says hi\nprivate\n",
        "unexpected stdout"
    );
    let ws = workspace.path();
    check!(
        log,
        std::fs::read_to_string(ws.join("nested/dir/file.txt")).unwrap() == "created\n",
        "a file created in the sandbox must appear on the host"
    );
    check!(
        log,
        !ws.join("from-host.txt").exists(),
        "a deletion in the sandbox must reach the host"
    );
    check!(
        log,
        !Path::new("/tmp").join(&tmp_name).exists(),
        "the sandbox's /tmp must not be the host's"
    );
}

// =============================================================================
// Network: isolated namespace + hosts-only name resolution
// =============================================================================

/// In an isolated session only loopback exists, exactly the allowlisted
/// names (and localhost) resolve, and the resolver files are the synthesized
/// read-only ones; the host's files are unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_isolated_network_resolves_only_allowlisted_names() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_isolated_network_resolves_only_allowlisted_names");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    check!(
        log,
        host_tool("getent").is_some(),
        "getent (glibc) is required on PATH to probe name resolution"
    );
    let host_hosts_before = std::fs::read("/etc/hosts").expect("read host /etc/hosts");
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &["mastodon.social"]);
    let script = r#"
        getent hosts mastodon.social; echo "allow=$?"
        getent hosts example.com; echo "deny=$?"
        getent hosts localhost > /dev/null; echo "localhost=$?"
        echo "resolv=[$(cat /etc/resolv.conf 2>/dev/null)]"
        grep '^hosts:' /etc/nsswitch.conf
        if (echo "127.0.0.1 example.com" >> /etc/hosts); then echo "hosts=writable"; else echo "hosts=read-only"; fi
        echo "staging=$(ls -d /tmp/.ah-hosts-only-* 2>/dev/null | wc -l)"
        if [ -e /run/nscd/socket ]; then echo "nscd=visible"; else echo "nscd=hidden"; fi
        echo "interfaces=$(tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' ' | tr '\n' ' ')"
    "#;
    let output = sandbox.run(&sh(script), Some(Duration::from_secs(60))).await.expect("run");
    log.record("resolution probes", &output);
    let stdout = output.stdout_lossy();

    check!(log, output.success(), "the probe script must succeed");
    check!(
        log,
        stdout.contains("allow=0"),
        "the allowlisted name must resolve"
    );
    check!(
        log,
        stdout
            .lines()
            .any(|l| l.starts_with("127.0.0.1") && l.contains("mastodon.social")),
        "the allowlisted name must resolve to loopback"
    );
    check!(
        log,
        stdout.lines().any(|l| l.starts_with("deny=") && l != "deny=0"),
        "a name outside the allowlist must not resolve"
    );
    check!(
        log,
        stdout.contains("localhost=0"),
        "localhost must resolve"
    );
    check!(
        log,
        stdout.contains("resolv=[]"),
        "resolv.conf must be empty"
    );
    check!(
        log,
        stdout.lines().any(|l| l.trim() == "hosts: files"),
        "nsswitch must resolve hosts from files only"
    );
    check!(
        log,
        stdout.contains("hosts=read-only"),
        "/etc/hosts must be read-only"
    );
    check!(
        log,
        stdout.contains("staging=0"),
        "the staged resolver files must not be reachable"
    );
    check!(
        log,
        stdout.contains("nscd=hidden"),
        "the host nscd socket must be hidden"
    );
    check!(
        log,
        stdout.lines().any(|l| l.trim_end() == "interfaces=lo"),
        "only the loopback interface may exist"
    );
    check!(
        log,
        std::fs::read("/etc/hosts").unwrap() == host_hosts_before,
        "the host /etc/hosts was modified"
    );
}

/// With an empty allowlist nothing but localhost resolves, and a host
/// network session (no isolation) sees the host's interfaces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_empty_allowlist_resolves_nothing_and_host_network_is_shared() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log =
        TestLog::new("session_empty_allowlist_resolves_nothing_and_host_network_is_shared");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let tight = isolated_sandbox(workspace.path(), &[]);
    let output = tight
        .run(
            &sh(r#"getent hosts mastodon.social; echo "allow=$?"; grep -v localhost /etc/hosts | wc -l"#),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run tight");
    log.record("default-tight", &output);
    let stdout = output.stdout_lossy();
    check!(
        log,
        stdout.lines().any(|l| l.starts_with("allow=") && l != "allow=0"),
        "nothing may resolve with an empty allowlist"
    );
    check!(
        log,
        stdout.lines().last().map(str::trim) == Some("0"),
        "the synthesized /etc/hosts must hold only localhost"
    );

    let host_interfaces = std::fs::read_to_string("/proc/net/dev").expect("host interfaces");
    let host_count = host_interfaces.lines().skip(2).count();
    let shared = SessionSandbox::new(SessionSandboxConfig {
        writable_paths: vec![workspace.path().to_path_buf()],
        readable_paths: sandbox_core::default_readable_paths(),
        hidden_paths: Vec::new(),
        network: SessionNetwork::Host,
    })
    .expect("host-network config");
    let output = shared
        .run(
            &sh("tail -n +3 /proc/net/dev | wc -l"),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run shared");
    log.record("host network", &output);
    check!(log, output.success(), "the host-network session must run");
    check!(
        log,
        output.stdout_lossy().trim() == host_count.to_string(),
        "a host-network session must see the host's {host_count} interfaces"
    );
}

// =============================================================================
// Identity and privileges: unprivileged user namespace, no setuid helper
// =============================================================================

/// The sandbox runs as the caller's own UID/GID through a single-line
/// identity map (written directly by the parent; `newuidmap` would have
/// produced a multi-range map), with no capabilities, NO_NEW_PRIVS, and the
/// seccomp filter, which denies creating further namespaces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_runs_unprivileged_without_setuid_helpers() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_runs_unprivileged_without_setuid_helpers");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = r#"
        echo "ids=$(id -u):$(id -g)"
        echo "uid_map=$(cat /proc/self/uid_map | tr -s ' ' | sed 's/^ //')"
        echo "uid_map_lines=$(wc -l < /proc/self/uid_map)"
        echo "gid_map=$(cat /proc/self/gid_map | tr -s ' ' | sed 's/^ //')"
        grep -E '^(NoNewPrivs|CapEff|CapPrm|CapBnd|CapAmb|Seccomp):' /proc/self/status
        if command -v unshare > /dev/null; then unshare -U true 2>/dev/null; echo "unshare=$?"; fi
    "#;
    let output = sandbox.run(&sh(script), Some(Duration::from_secs(60))).await.expect("run");
    log.record("identity probes", &output);
    let stdout = output.stdout_lossy();
    let field = |name: &str| {
        stdout
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}:")).map(|v| v.trim().to_string()))
    };

    check!(log, output.success(), "the probe script must succeed");
    check!(
        log,
        stdout.contains(&format!("ids={uid}:{gid}")),
        "must run as the caller"
    );
    check!(
        log,
        stdout.contains(&format!("uid_map={uid} {uid} 1")),
        "the UID map must be the identity map of the caller"
    );
    check!(
        log,
        stdout.contains("uid_map_lines=1"),
        "exactly one UID range may be mapped"
    );
    check!(
        log,
        stdout.contains(&format!("gid_map={gid} {gid} 1")),
        "the GID map must be the identity map of the caller"
    );
    check!(
        log,
        field("NoNewPrivs").as_deref() == Some("1"),
        "NO_NEW_PRIVS must be set"
    );
    for cap in ["CapEff", "CapPrm", "CapBnd", "CapAmb"] {
        check!(
            log,
            field(cap).is_some_and(|v| v.chars().all(|c| c == '0')),
            "{cap} must be empty"
        );
    }
    check!(
        log,
        field("Seccomp").as_deref() == Some("2"),
        "the seccomp filter must be installed (mode 2)"
    );
    if host_tool("unshare").is_some() {
        check!(
            log,
            stdout.lines().any(|l| l.starts_with("unshare=") && l != "unshare=0"),
            "creating a namespace inside the sandbox must be denied"
        );
    }
}

// =============================================================================
// Lifecycle API
// =============================================================================

/// stdout, stderr and the exit code are reported separately and exactly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_captures_stdout_stderr_and_exit_code() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_captures_stdout_stderr_and_exit_code");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let output = sandbox
        .run(
            &sh("printf to-stdout; printf to-stderr >&2; exit 7"),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run");
    log.record("exit 7", &output);
    check!(log, output.code() == Some(7), "the exit code must be 7");
    check!(
        log,
        !output.success() && !output.timed_out,
        "exit 7 is a failure, not a timeout"
    );
    check!(
        log,
        output.stdout_lossy() == "to-stdout",
        "stdout must be exact"
    );
    check!(
        log,
        output.stderr_lossy().contains("to-stderr"),
        "stderr must be captured"
    );
    check!(
        log,
        !output.stdout_lossy().contains("to-stderr"),
        "streams must not mix"
    );

    let missing = sandbox
        .run(
            &SessionCommand::new(["/nonexistent/ah-no-such-binary"]),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run missing binary");
    log.record("missing binary", &missing);
    check!(
        log,
        missing.code() == Some(127),
        "a missing program must exit 127, like sh"
    );
}

/// `run_with_stdin` hands the sandboxed command the caller's file as stdin,
/// although the file lies in a host directory the sandbox cannot see; plain
/// `run` keeps stdin at `/dev/null` (the control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_run_with_stdin_delivers_a_host_file() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_run_with_stdin_delivers_a_host_file");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let hidden = host_scratch_dir();
    let request = hidden.path().join("request.json");
    std::fs::write(&request, "{\"op\":\"plan\"}\n").expect("write request");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = format!(
        "cat; test -e '{}' && echo visible >&2; exit 0",
        request.display()
    );

    let output = sandbox
        .run_with_stdin(
            &sh(&script),
            std::fs::File::open(&request).expect("open request"),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run with stdin");
    log.record("with stdin", &output);
    check!(log, output.success(), "the command must succeed");
    check!(
        log,
        output.stdout_lossy() == "{\"op\":\"plan\"}\n",
        "stdin must be the caller's file, byte for byte"
    );
    check!(
        log,
        !output.stderr_lossy().contains("visible"),
        "the file's own path must stay hidden from the sandbox"
    );

    let control = sandbox
        .run(&sh("cat; exit 0"), Some(Duration::from_secs(60)))
        .await
        .expect("run without stdin");
    log.record("control", &control);
    check!(
        log,
        control.success() && control.stdout_lossy().is_empty(),
        "plain run reads /dev/null"
    );
}

/// The command's environment is exactly the caller's variables plus the
/// sandbox marker and, when the caller sets no `PATH`, the default one, which
/// is also the `PATH` the program is looked up on (not the supervisor's).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_environment_is_exactly_the_callers() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_environment_is_exactly_the_callers");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    // No PATH: `sh` must be found on DEFAULT_SESSION_PATH. The listing uses
    // only shell builtins, since the default PATH may lack coreutils.
    let command =
        SessionCommand::new(["sh", "-c", "export -p"]).env("AH_SESSION_PROBE", "probe value");
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("environment", &output);
    check!(log, output.success(), "the default PATH must find sh");
    let exported: Vec<String> = output
        .stdout_lossy()
        .lines()
        .filter_map(|line| {
            let decl = line.strip_prefix("declare -x ").or_else(|| line.strip_prefix("export "))?;
            Some(decl.split('=').next().unwrap_or(decl).to_string())
        })
        .collect();
    log.note(format!("exported: {exported:?}"));
    let stdout = output.stdout_lossy();
    check!(
        log,
        stdout.contains(&format!("PATH=\"{}\"", sandbox_core::DEFAULT_SESSION_PATH))
            || stdout.contains(&format!("PATH='{}'", sandbox_core::DEFAULT_SESSION_PATH)),
        "PATH must default to DEFAULT_SESSION_PATH"
    );
    check!(
        log,
        stdout.contains("AH_SESSION_PROBE=\"probe value\"")
            || stdout.contains("AH_SESSION_PROBE='probe value'"),
        "the caller's variable must be passed through"
    );
    check!(
        log,
        stdout.contains("container=\"agent-harbor-sandbox\"")
            || stdout.contains("container='agent-harbor-sandbox'"),
        "the sandbox marker must be set"
    );
    // The agent-sandbox marker of SDS3 (`AH_AGENT_SANDBOX=1`): the setup
    // helper sets it for every workload, so a process inside never tries to
    // load the daemon key.
    check!(
        log,
        stdout.contains("AH_AGENT_SANDBOX=\"1\"") || stdout.contains("AH_AGENT_SANDBOX='1'"),
        "the agent-sandbox marker must be set"
    );
    // Shells add PWD/SHLVL/OLDPWD/_ themselves; nothing else may leak in.
    let allowed = [
        "PATH",
        "AH_SESSION_PROBE",
        "container",
        "AH_AGENT_SANDBOX",
        "PWD",
        "SHLVL",
        "OLDPWD",
        "_",
    ];
    let leaked: Vec<&String> =
        exported.iter().filter(|name| !allowed.contains(&name.as_str())).collect();
    check!(
        log,
        leaked.is_empty(),
        "supervisor variables leaked in: {leaked:?}"
    );
}

/// Output larger than any pipe buffer is captured completely (the readers
/// drain concurrently with the workload, so it never blocks).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_captures_large_output_without_blocking() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_captures_large_output_without_blocking");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    const SIZE: usize = 4 * 1024 * 1024;
    let output = sandbox
        .run(
            &sh(&format!(
                "head -c {SIZE} /dev/zero; head -c {SIZE} /dev/zero >&2"
            )),
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("run");
    log.note(format!(
        "status={:?} stdout={} stderr={}",
        output.status,
        output.stdout.len(),
        output.stderr.len()
    ));
    check!(log, output.success(), "the writer must finish");
    check!(
        log,
        output.stdout.len() == SIZE,
        "all of stdout must be captured"
    );
    check!(
        log,
        output.stderr.len() >= SIZE,
        "all of stderr must be captured"
    );
}

/// Start a sandbox whose workload leaves a background process (identified by
/// `token` in its command line) and wait until it is up.
async fn spawn_with_background_process(
    sandbox: &SessionSandbox,
    workspace: &Path,
    token: &str,
    log: &mut TestLog,
) -> sandbox_core::SandboxedChild {
    let background = workspace.join(format!("bg-{token}.sh"));
    std::fs::write(&background, "sleep 600\n").expect("write background script");
    let started = workspace.join("started");
    let script = format!(
        "sh '{}' & echo up > '{}'; wait",
        background.display(),
        started.display()
    );
    let child = sandbox.spawn(&sh(&script)).await.expect("spawn");
    log.note(format!("spawned sandbox, first child pid {}", child.id()));
    let up = eventually(Duration::from_secs(20), || started.exists()).await;
    check!(log, up, "the sandboxed workload never started");
    let visible = eventually(Duration::from_secs(5), || {
        !host_processes_with(token).is_empty()
    })
    .await;
    check!(
        log,
        visible,
        "the background process must be visible from the host"
    );
    child
}

/// `kill` stops every process of the sandbox, including background ones,
/// and the status reports the kill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_kill_tears_down_the_whole_sandbox() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_kill_tears_down_the_whole_sandbox");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let token = unique_token();
    let child = spawn_with_background_process(&sandbox, workspace.path(), &token, &mut log).await;

    child.kill().expect("kill");
    child.kill().expect("a second kill is harmless");
    let output = child.wait_with_output().await.expect("wait after kill");
    log.record("killed", &output);
    check!(
        log,
        !output.success(),
        "a killed sandbox must not report success"
    );
    check!(log, !output.timed_out, "a kill is not a timeout");
    let gone = eventually(Duration::from_secs(10), || {
        host_processes_with(&token).is_empty()
    })
    .await;
    check!(
        log,
        gone,
        "processes survived the kill: {:?}",
        host_processes_with(&token)
    );
}

/// A deadline kills the sandbox and is reported as a timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_timeout_kills_and_reports_timed_out() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_timeout_kills_and_reports_timed_out");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let started = Instant::now();
    // The deadline has to outlast the sandbox's own startup, not just the
    // command's. `echo before` takes microseconds, but bringing up the
    // namespaces and mounts around it does not, and the budget is measured
    // from before that work: on a cold runner 2 s expired during setup, the
    // echo never ran, and the last check -- that output from before the
    // deadline is kept -- saw an empty stdout and failed (run 41802581961,
    // `elapsed=3.09s`, `timed_out=true`, stdout empty).
    //
    // 10 s: five times the startup that overran 2 s, a sixtieth of the
    // `sleep 600` it has to interrupt, and it leaves the `elapsed < 30 s`
    // check below ~19 s of headroom rather than the ~14 s a larger figure
    // would. Every assertion still means what it did: the run times out,
    // it is not a success, and the kill is prompt.
    let output = sandbox
        .run(&sh("echo before; sleep 600"), Some(Duration::from_secs(10)))
        .await
        .expect("run with deadline");
    let elapsed = started.elapsed();
    log.record("timed out", &output);
    log.note(format!("elapsed={elapsed:?}"));
    check!(log, output.timed_out, "the deadline must be reported");
    check!(log, !output.success(), "a timed-out run is not a success");
    check!(
        log,
        elapsed < Duration::from_secs(30),
        "the kill must be prompt"
    );
    check!(
        log,
        output.stdout_lossy() == "before\n",
        "output before the deadline is kept"
    );
}

/// Dropping an un-waited child tears the sandbox down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_drop_tears_down_the_sandbox() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_drop_tears_down_the_sandbox");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let token = unique_token();
    let child = spawn_with_background_process(&sandbox, workspace.path(), &token, &mut log).await;
    drop(child);
    let gone = eventually(Duration::from_secs(10), || {
        host_processes_with(&token).is_empty()
    })
    .await;
    check!(
        log,
        gone,
        "processes survived dropping the child: {:?}",
        host_processes_with(&token)
    );
}

/// Several sessions run concurrently from one multi-threaded supervisor,
/// each confined to its own workspace (no shared global state between
/// launches).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_concurrent_sandboxes_stay_separate() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_concurrent_sandboxes_stay_separate");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspaces: Vec<tempfile::TempDir> =
        (0..4).map(|_| tempfile::TempDir::new().expect("workspace")).collect();
    let runs = workspaces.iter().enumerate().map(|(index, ws)| {
        let sandbox = isolated_sandbox(ws.path(), &[]);
        // Each session tries to write into every workspace; only its own
        // may succeed.
        let others: Vec<String> = workspaces
            .iter()
            .map(|w| w.path().display().to_string())
            .collect();
        let script = format!(
            "for w in {}; do (echo {index} > \"$w/from-{index}\") 2>/dev/null; done; echo done-{index}",
            others.join(" ")
        );
        async move { sandbox.run(&sh(&script), Some(Duration::from_secs(60))).await }
    });
    let outputs = futures_join_all(runs).await;
    for (index, output) in outputs.into_iter().enumerate() {
        let output = output.expect("run");
        log.record(&format!("session {index}"), &output);
        check!(log, output.success(), "session {index} must succeed");
        check!(
            log,
            output.stdout_lossy() == format!("done-{index}\n"),
            "session {index} output must be its own"
        );
    }
    for (owner, ws) in workspaces.iter().enumerate() {
        for writer in 0..workspaces.len() {
            let written = ws.path().join(format!("from-{writer}")).exists();
            check!(
                log,
                written == (owner == writer),
                "workspace {owner}: write from session {writer} {}",
                if written { "leaked in" } else { "is missing" }
            );
        }
    }
}

/// Minimal `join_all` over spawned tasks, so the runs proceed in parallel on
/// the multi-threaded runtime.
async fn futures_join_all<F, T>(futures: impl Iterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handles: Vec<_> = futures.map(tokio::spawn).collect();
    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        results.push(handle.await.expect("session task panicked"));
    }
    results
}

// =============================================================================
// Read visibility: the bubblewrap provider's view, not the whole host
// =============================================================================

/// Host Unix sockets under `/run` (the daemons a visible `/run` would hand
/// to the workload).
fn host_run_sockets() -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::from("/run")];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_socket() {
                found.push(entry.path());
            } else if file_type.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    found
}

/// The default view is the bubblewrap provider's: the system directories
/// are readable and the default PATH works, but the user's files and every
/// host daemon socket under `/run` are gone (a read-only mount does not stop
/// `connect(2)`), while the workspace below the hidden `/home` stays
/// writable. A whole-tree sandbox (`readable_paths = ["/"]`) run with the
/// same probe sees the marker, proving the probe detects exposure, but not
/// the sockets: `/run` is hidden in every posture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_default_view_hides_host_files_and_daemon_sockets() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_default_view_hides_host_files_and_daemon_sockets");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let outside = host_scratch_dir();
    let marker = outside.path().join("host-secret.txt");
    std::fs::write(&marker, "secret").expect("seed host marker");
    let host_sockets = host_run_sockets();
    log.note(format!("host sockets under /run: {host_sockets:?}"));

    let script = r#"
        if [ -e "$MARKER" ]; then echo "marker=visible"; else echo "marker=hidden"; fi
        # `[ -S ]` stats the path (find's -type trusts the directory entry,
        # which still says "socket" when /dev/null is mounted over one).
        find /run 2>/dev/null | while read -r p; do
            if [ -S "$p" ]; then echo "socket: $p"; fi
        done > "$WORKSPACE/sockets"
        echo "sockets=$(wc -l < "$WORKSPACE/sockets")"
        cat "$WORKSPACE/sockets"
        if [ -r /etc/passwd ]; then echo "etc=readable"; fi
        if ls /nix/store > /dev/null 2>&1; then echo "nix=readable"; fi
        if (echo x > "$WORKSPACE/probe"); then echo "workspace=writable"; fi
        if (echo x > /nix/escape-probe) 2>/dev/null; then echo "nix=writable"; fi
    "#;
    // No PATH: the default one (through /run/current-system on NixOS, or
    // /usr/bin) must find the tools in the restricted view.
    let probe = |workspace: &Path| {
        SessionCommand::new(["sh", "-c", script])
            .env("MARKER", marker.display().to_string())
            .env("WORKSPACE", workspace.display().to_string())
    };

    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let output = sandbox
        .run(&probe(workspace.path()), Some(Duration::from_secs(60)))
        .await
        .expect("run default view");
    log.record("default view", &output);
    let stdout = output.stdout_lossy();
    check!(
        log,
        output.success(),
        "the probe must run on the default PATH"
    );
    check!(
        log,
        stdout.contains("marker=hidden"),
        "a host file outside the readable paths must be hidden"
    );
    check!(
        log,
        stdout.contains("sockets=0"),
        "no host socket under /run may be reachable"
    );
    check!(
        log,
        stdout.contains("etc=readable"),
        "/etc must be readable"
    );
    check!(
        log,
        stdout.contains("nix=readable"),
        "/nix must be readable"
    );
    check!(
        log,
        stdout.contains("workspace=writable"),
        "the workspace must stay writable below the hidden /home"
    );
    check!(
        log,
        !stdout.contains("nix=writable"),
        "/nix must not be writable"
    );
    check!(
        log,
        std::fs::read_to_string(workspace.path().join("probe")).unwrap() == "x\n",
        "the workspace write must reach the host"
    );

    // Control: the whole host tree shows what the default view hides.
    let mut whole = SessionSandboxConfig::isolated(workspace.path(), Vec::new());
    whole.readable_paths = vec![PathBuf::from("/")];
    let whole = SessionSandbox::new(whole).expect("whole-tree config");
    let output = whole
        .run(&probe(workspace.path()), Some(Duration::from_secs(60)))
        .await
        .expect("run whole-tree view");
    log.record("whole-tree control", &output);
    let stdout = output.stdout_lossy();
    check!(
        log,
        stdout.contains("marker=visible"),
        "control: the whole-tree view must show the host marker"
    );
    // Every posture hides the host's `/run` but its kept entries
    // (Local-Sandboxing-on-Linux.md §5.4.1, "Root-run daemons are hidden"),
    // and an isolated session hides nscd's socket, the only kept one: even
    // the whole-tree view reaches no host daemon socket there.
    check!(
        log,
        stdout.contains("sockets=0"),
        "the whole-tree view must not expose any of the host's {} /run sockets either",
        host_sockets.len()
    );
}

/// A descriptor the supervisor left inheritable (no `O_CLOEXEC`) does not
/// reach the workload: it gets stdin, stdout and stderr only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_inherited_descriptors_do_not_reach_the_workload() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    use std::os::fd::AsRawFd as _;
    let mut log = TestLog::new("session_inherited_descriptors_do_not_reach_the_workload");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    const LEAKED_FD: i32 = 345;
    let workspace = tempfile::TempDir::new().expect("workspace");
    let secret = workspace.path().join("secret");
    std::fs::write(&secret, "supervisor-only").unwrap();
    let file = File::open(&secret).expect("open secret");
    // dup2 clears FD_CLOEXEC on the new descriptor: inheritable on purpose.
    nix::unistd::dup2(file.as_raw_fd(), LEAKED_FD).expect("dup2");
    let flags = nix::fcntl::fcntl(LEAKED_FD, nix::fcntl::FcntlArg::F_GETFD).expect("F_GETFD");
    assert_eq!(
        flags & nix::libc::FD_CLOEXEC,
        0,
        "precondition: inheritable"
    );

    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = format!(
        "if [ -e /proc/self/fd/{LEAKED_FD} ]; then echo leaked; else echo clean; fi; \
         for fd in /proc/self/fd/*; do echo \"fd=${{fd##*/}}\"; done"
    );
    let output = sandbox.run(&sh(&script), Some(Duration::from_secs(60))).await.expect("run");
    let _ = nix::unistd::close(LEAKED_FD);
    log.record("descriptor probe", &output);
    let stdout = output.stdout_lossy();
    check!(log, output.success(), "the probe must succeed");
    check!(
        log,
        stdout.contains("clean"),
        "the inheritable supervisor descriptor reached the workload"
    );
    // The glob itself opens one directory descriptor; nothing else beyond
    // the standard streams may be open.
    let fds: Vec<&str> = stdout.lines().filter_map(|l| l.strip_prefix("fd=")).collect();
    check!(
        log,
        fds.iter().filter(|fd| !["0", "1", "2"].contains(fd)).count() <= 1,
        "unexpected descriptors in the workload: {fds:?}"
    );
}

/// Cancelling a wait (the future is dropped, as by `select!` or an outer
/// timeout) still tears the sandbox down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_cancelled_wait_tears_down_the_sandbox() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_cancelled_wait_tears_down_the_sandbox");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let token = unique_token();
    let child = spawn_with_background_process(&sandbox, workspace.path(), &token, &mut log).await;
    let waited = tokio::time::timeout(Duration::from_millis(200), child.wait_with_output()).await;
    check!(
        log,
        waited.is_err(),
        "the wait must still be pending when cancelled"
    );
    let gone = eventually(Duration::from_secs(10), || {
        host_processes_with(&token).is_empty()
    })
    .await;
    check!(
        log,
        gone,
        "processes survived a cancelled wait: {:?}",
        host_processes_with(&token)
    );
}

/// `/dev` is bubblewrap's minimal tree: the harmless character devices and
/// a pseudo-terminal instance of its own. No host terminal (the caller's own
/// shells among them) and no host device such as `/dev/kvm` is reachable,
/// the devices work, and allocating a new pseudo-terminal still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_dev_is_minimal_with_private_pseudo_terminals() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_dev_is_minimal_with_private_pseudo_terminals");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    check!(
        log,
        host_tool("script").is_some(),
        "script (util-linux) is required on PATH to allocate a pseudo-terminal"
    );
    let host_ptys: Vec<String> = std::fs::read_dir("/dev/pts")
        .expect("list host /dev/pts")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "ptmx")
        .collect();
    log.note(format!("host ptys: {host_ptys:?}"));
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = r#"
        echo "dev=$(ls -A /dev | sort | tr '\n' ' ')"
        echo "before=$(ls /dev/pts | grep -v '^ptmx$' | tr '\n' ' ')"
        echo "zero=$(head -c 4 /dev/zero | od -An -tx1 | tr -d ' ')"
        echo "urandom=$(head -c 16 /dev/urandom | wc -c)"
        echo discard > /dev/null && echo "null=ok"
        echo shared > /dev/shm/probe && echo "shm=$(cat /dev/shm/probe)"
        script -qec 'tty' /dev/null | tr -d '\r'
    "#;
    let output = sandbox.run(&sh(script), Some(Duration::from_secs(60))).await.expect("run");
    log.record("dev probes", &output);
    let stdout = output.stdout_lossy();
    check!(log, output.success(), "the probe must succeed");
    check!(
        log,
        stdout.lines().any(|l| l.trim_end()
            == "dev=fd full null ptmx pts random shm stderr stdin stdout tty urandom zero"),
        "/dev must hold exactly the minimal set"
    );
    check!(
        log,
        stdout.lines().any(|l| l.trim_end() == "before="),
        "no host pseudo-terminal may be visible (host has {host_ptys:?})"
    );
    for expected in ["zero=00000000", "urandom=16", "null=ok", "shm=shared"] {
        check!(log, stdout.contains(expected), "expected {expected}");
    }
    check!(
        log,
        stdout.lines().any(|l| l.trim() == "/dev/pts/0"),
        "a new pseudo-terminal must be allocated in the private instance"
    );
}

/// A workspace below `/dev/shm` (where test harnesses put fast scratch
/// workspaces; the bubblewrap provider had a regression test for it) stays
/// at its path and writable across the minimal `/dev` and the private
/// `/dev/shm`, which hides everything else there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_workspace_below_dev_shm_stays_writable() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_workspace_below_dev_shm_stays_writable");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    check!(
        log,
        Path::new("/dev/shm").is_dir(),
        "this host has no /dev/shm to place the workspace in"
    );
    let workspace = tempfile::TempDir::new_in("/dev/shm").expect("workspace below /dev/shm");
    let sibling = tempfile::TempDir::new_in("/dev/shm").expect("sibling below /dev/shm");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = r#"
        echo inside > "$WORKSPACE/from-sandbox" && echo "workspace=writable"
        if [ -e "$SIBLING" ]; then echo "sibling=visible"; else echo "sibling=hidden"; fi
    "#;
    let command = sh(script)
        .current_dir(workspace.path())
        .env("WORKSPACE", workspace.path().display().to_string())
        .env("SIBLING", sibling.path().display().to_string());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("dev/shm workspace", &output);
    let stdout = output.stdout_lossy();
    check!(
        log,
        output.success(),
        "the command must start in the workspace"
    );
    check!(
        log,
        stdout.contains("workspace=writable"),
        "the workspace must be writable"
    );
    check!(
        log,
        stdout.contains("sibling=hidden"),
        "the rest of the host /dev/shm must stay private"
    );
    check!(
        log,
        std::fs::read_to_string(workspace.path().join("from-sandbox")).unwrap() == "inside\n",
        "the write must reach the host workspace"
    );
}

/// A sandbox that cannot be set up does not run the command and says why on
/// the captured stderr (`agent-harbor sandbox: ...`, as bubblewrap prints
/// `bwrap: ...`), even with no `tracing` subscriber installed, as here.
/// Before the fix the run ended with status 1 and empty output, which a
/// caller could not tell apart from a command that exited 1 silently. The
/// failure is provoked by removing the workspace after the configuration
/// was validated (the workspace is bound again at every launch).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_setup_failure_is_reported_on_stderr() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_setup_failure_is_reported_on_stderr");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let path = sandbox.config().writable_paths[0].clone();
    std::fs::remove_dir(&path).expect("remove the workspace after validation");
    let output = sandbox
        .run(&sh("echo SHOULD_NOT_RUN"), Some(Duration::from_secs(60)))
        .await
        .expect("run");
    log.record("run without its workspace", &output);
    check!(
        log,
        !output.success() && !output.timed_out,
        "the run must fail"
    );
    check!(
        log,
        !output.stdout_lossy().contains("SHOULD_NOT_RUN"),
        "the command must not run"
    );
    let stderr = output.stderr_lossy();
    check!(
        log,
        stderr.lines().any(
            |l| l.starts_with("agent-harbor sandbox: ") && l.contains(&*path.to_string_lossy())
        ),
        "stderr must name the setup failure and the missing workspace {}",
        path.display()
    );
}

/// The workspace is pinned when the sandbox is validated: a workspace
/// renamed away and replaced afterwards, by a symlink to another directory
/// or by another directory, is never written. The launch fails closed with
/// a setup error naming the workspace (both through the default working
/// directory and an absolute path), and the swap target stays empty. Once
/// the original is back at its path, commands run in it again. Before the
/// pinning, the sandbox bound whatever the path resolved to at launch, and
/// the writes landed in the swap target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_workspace_swapped_after_validation_is_never_written() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_workspace_swapped_after_validation_is_never_written");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let root = tempfile::TempDir::new().expect("root");
    let root = std::fs::canonicalize(root.path()).expect("canonical root");
    let ws = root.join("workspace");
    std::fs::create_dir(&ws).expect("create workspace");
    let sandbox = isolated_sandbox(&ws, &[]);
    let moved = root.join("validated-moved-away");
    let target = root.join("swap-target");
    std::fs::create_dir(&target).expect("create swap target");
    let entries = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|it| it.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default()
    };
    let script = format!(
        "echo relative > marker-relative; echo absolute > '{}/marker-absolute'; echo RAN",
        ws.display()
    );

    std::fs::rename(&ws, &moved).expect("rename the workspace away");
    std::os::unix::fs::symlink(&target, &ws).expect("symlink in its place");
    for swap in ["symlink to another directory", "another directory"] {
        if swap == "another directory" {
            std::fs::remove_file(&ws).expect("remove the symlink");
            std::fs::rename(&target, &ws).expect("move the other directory in");
        }
        let output = sandbox.run(&sh(&script), Some(Duration::from_secs(60))).await.expect("run");
        log.record(swap, &output);
        let target_now = if swap == "another directory" {
            &ws
        } else {
            &target
        };
        check!(
            log,
            entries(target_now).is_empty(),
            "{swap}: the sandbox wrote into the swap target: {:?}",
            entries(target_now)
        );
        check!(
            log,
            !output.success() && !output.stdout_lossy().contains("RAN"),
            "{swap}: the launch must fail closed"
        );
        check!(
            log,
            output.stderr_lossy().lines().any(|l| l.starts_with("agent-harbor sandbox: ")
                && l.contains(&*ws.to_string_lossy())
                && l.contains("no longer the directory that was validated")),
            "{swap}: stderr must name the swapped workspace"
        );
        check!(
            log,
            entries(&moved).is_empty(),
            "{swap}: nothing may run, so nothing is written: {:?}",
            entries(&moved)
        );
    }

    // The validated directory back at its path: commands run in it again.
    std::fs::rename(&ws, &target).expect("move the other directory out");
    std::fs::rename(&moved, &ws).expect("move the workspace back");
    let output = sandbox.run(&sh(&script), Some(Duration::from_secs(60))).await.expect("run");
    log.record("restored", &output);
    check!(log, output.success(), "the restored workspace must work");
    let mut written = entries(&ws);
    written.sort();
    check!(
        log,
        written == ["marker-absolute", "marker-relative"],
        "the restored workspace must hold the writes: {written:?}"
    );
    check!(
        log,
        entries(&target).is_empty(),
        "the swap target stays empty"
    );
}

/// A command without a working directory starts in the workspace, not in
/// the supervisor's directory: the test process runs from its crate
/// directory under the hidden `/home`, and an inherited directory there
/// would let relative paths read the hidden host tree past the covering
/// mount.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_without_working_dir_starts_in_the_workspace() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_without_working_dir_starts_in_the_workspace");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let supervisor_cwd = std::env::current_dir().expect("supervisor cwd");
    let probe_name = "Cargo.toml";
    check!(
        log,
        supervisor_cwd.join(probe_name).is_file(),
        "precondition: the supervisor runs from its crate directory"
    );
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let script = format!(
        "echo \"pwd=$(pwd -P)\"; if [ -e {probe_name} ]; then echo leaked; else echo contained; fi"
    );
    let output = sandbox.run(&sh(&script), Some(Duration::from_secs(60))).await.expect("run");
    log.record("cwd probe", &output);
    let stdout = output.stdout_lossy();
    let workspace_real = std::fs::canonicalize(workspace.path()).unwrap();
    check!(log, output.success(), "the probe must succeed");
    check!(
        log,
        stdout.contains(&format!("pwd={}", workspace_real.display())),
        "the command must start in the workspace"
    );
    check!(
        log,
        stdout.contains("contained"),
        "the supervisor's directory {} leaked into the sandbox",
        supervisor_cwd.display()
    );
}

// =============================================================================
// Review fixes outside the session API (2026-10-09)
// =============================================================================

/// The seccomp argument probe the retired bubblewrap provider's e2e test shared;
/// see the script's docstring for what it prints and why.
const SECCOMP_ARGUMENT_PROBE: &str =
    include_str!("../../sandbox-seccomp/tests/fixtures/seccomp_argument_probe.py");

/// The session's seccomp filter denies terminal input injection
/// (`TIOCSTI`, `TIOCLINUX`) and `AF_VSOCK` sockets, which reach the host or
/// hypervisor around the network namespace, including with the upper half of
/// the argument register set; ordinary sockets keep working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_seccomp_denies_terminal_injection_and_vsock() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_seccomp_denies_terminal_injection_and_vsock");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let python = host_tool("python3");
    check!(
        log,
        python.is_some(),
        "python3 is required on PATH for the probe"
    );
    let python = python.unwrap();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let command = SessionCommand::new([
        python.to_string_lossy().into_owned(),
        "-c".to_string(),
        SECCOMP_ARGUMENT_PROBE.to_string(),
    ])
    .env("PATH", host_path());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("seccomp argument probes", &output);
    let stdout = output.stdout_lossy();
    check!(log, output.success(), "the probe must succeed");
    for expected in [
        "tiocsti=EPERM",
        "tiocsti_high=EPERM",
        "tioclinux=EPERM",
        "vsock=EAFNOSUPPORT",
        "vsock_high=EAFNOSUPPORT",
        "unix=ok",
        "inet=ok",
    ] {
        check!(
            log,
            stdout.lines().any(|l| l.trim_end() == expected),
            "expected {expected}"
        );
    }
}

/// The probe of the terminal rules every launch installs, shared with the
/// sandbox-seccomp and ah-cli tests; see its docstring.
const TERMINAL_IOCTL_PROBE: &str =
    include_str!("../../sandbox-seccomp/tests/fixtures/terminal_ioctl_probe.py");

/// What the terminal probe reports, label by label, run with `python3 -c`.
fn terminal_probe_report(stdout: &str) -> std::collections::BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| line.trim_end().split_once('='))
        .map(|(label, outcome)| (label.to_string(), outcome.to_string()))
        .collect()
}

/// What is wrong with the terminal probe's report `got` from inside a
/// session sandbox, given its unfiltered report `control`: every injection,
/// the probe's and its child's, through the 64-bit entry point (upper half of
/// the request set included) and, on x86_64, the i386 and x32 ones, must be
/// refused (`EPERM`, or for a 32-bit call the kill by `SIGSYS`: the session's
/// deny-risky filter holds the native architecture alone), and `TIOCGWINSZ`
/// must work;
/// unfiltered, none of them may answer `EPERM` or be killed, so the kernel's
/// own refusal (`EIO` with `dev.tty.legacy_tiocsti` = 0) cannot pass for the
/// filter's.
fn terminal_probe_failures(
    control: &std::collections::BTreeMap<String, String>,
    got: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let mut wanted: Vec<(&str, bool)> = [
        "tiocsti",
        "tiocsti_high",
        "tioclinux",
        "tioclinux_high",
        "child_tiocsti",
        "child_tiocsti_high",
        "child_tioclinux",
        "child_tioclinux_high",
    ]
    .into_iter()
    .map(|label| (label, false))
    .collect();
    if cfg!(target_arch = "x86_64") {
        // The i386 calls only where the kernel makes them (ia32 emulation):
        // the unfiltered i386 `getpid` answered.
        let i386_here = control.get("i386_getpid").map(String::as_str) == Some("ok");
        let i386_labels: &[&str] = if i386_here {
            &[
                "i386_tiocsti",
                "i386_tioclinux",
                "child_i386_tiocsti",
                "child_i386_tioclinux",
            ]
        } else {
            &[]
        };
        for label in i386_labels.iter().copied().chain([
            "x32_tiocsti",
            "x32_tioclinux",
            "child_x32_tiocsti",
            "child_x32_tioclinux",
        ]) {
            wanted.push((label, true));
        }
    }
    let mut failures = Vec::new();
    for (label, i386) in wanted {
        let before = control.get(label).map(String::as_str);
        if before.is_none_or(|o| o == "EPERM" || o.starts_with("killed-")) {
            failures.push(format!(
                "unfiltered {label}={before:?}: the filter's refusal cannot be told apart"
            ));
        }
        let inside = got.get(label).map(String::as_str);
        let refused = inside == Some("EPERM") || (i386 && inside == Some("killed-SIGSYS"));
        if !refused {
            failures.push(format!("inside {label}={inside:?}, not refused"));
        }
    }
    for label in ["winsize", "child_winsize"] {
        for (what, report) in [("unfiltered", control), ("inside", got)] {
            if report.get(label).map(String::as_str) != Some("ok") {
                failures.push(format!("{what} {label} is not ok"));
            }
        }
    }
    failures
}

/// Why the unfiltered control cannot tell the filter's refusal apart, when
/// that is because this test process already runs under a seccomp filter
/// (inside an `ah` launch every process has the terminal rules, so the
/// control answers `EPERM` itself): then the test is not proven here and
/// records a tracked skip instead of failing.
fn inherited_filter(control: &std::collections::BTreeMap<String, String>) -> Option<String> {
    let refused_already = ["tiocsti", "tioclinux"]
        .iter()
        .any(|label| control.get(*label).map(String::as_str) == Some("EPERM"));
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mode = status.lines().find_map(|line| line.strip_prefix("Seccomp:")).map(str::trim);
    (refused_already && mode == Some("2")).then(|| {
        "NOT PROVEN HERE: this test runs under an inherited seccomp filter (Seccomp: 2 in \
         /proc/self/status), so its unfiltered control already answers EPERM; run it outside \
         any sandbox"
            .to_string()
    })
}

/// The terminal probe run unfiltered on the host, with `python`: the
/// control of the terminal tests (its own pseudo-terminal, never the one the
/// tests run in).
fn unfiltered_terminal_probe(
    log: &mut TestLog,
    python: &Path,
) -> std::collections::BTreeMap<String, String> {
    use ah_process_output::ReliableOutput as _;
    let output = std::process::Command::new(python)
        .args(["-c", TERMINAL_IOCTL_PROBE])
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .expect("run the unfiltered terminal probe");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.note(format!(
        "unfiltered terminal probe ({}):\n{stdout}",
        output.status
    ));
    check!(
        log,
        output.status.success(),
        "the unfiltered probe must succeed"
    );
    terminal_probe_report(&stdout)
}

/// A session workload and its child cannot inject terminal input, through
/// the 64-bit entry point with or without the upper half of the request set,
/// nor through the i386 and x32 ones (x86_64), on a pseudo-terminal of their own;
/// `TIOCGWINSZ` keeps working. The control is the same probe unfiltered on
/// the host, which no call answers with `EPERM`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_refuses_terminal_injection_of_the_workload_and_its_child() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_refuses_terminal_injection_of_the_workload_and_its_child");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let python = host_tool("python3");
    check!(
        log,
        python.is_some(),
        "python3 is required on PATH for the probe"
    );
    let python = python.unwrap();
    if !cfg!(target_arch = "x86_64") {
        log.note("NOT PROVEN HERE: the i386 entry point (not an x86_64 machine)");
    }
    let control = unfiltered_terminal_probe(&mut log, &python);
    if let Some(reason) = inherited_filter(&control) {
        log.note(&reason);
        ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
        return;
    }
    if cfg!(target_arch = "x86_64") && control.get("i386_getpid").map(String::as_str) != Some("ok")
    {
        log.note("NOT PROVEN HERE: the i386 entry point (this kernel has no ia32 emulation)");
    }
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let command = SessionCommand::new([
        python.to_string_lossy().into_owned(),
        "-c".to_string(),
        TERMINAL_IOCTL_PROBE.to_string(),
    ])
    .env("PATH", host_path());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("terminal probe in the session", &output);
    check!(log, output.success(), "the probe must succeed");
    let failures =
        terminal_probe_failures(&control, &terminal_probe_report(&output.stdout_lossy()));
    check!(log, failures.is_empty(), "{}", failures.join("; "));
}

/// A session workload cannot create a nested user namespace through
/// `clone(2)` (`EPERM`) or `clone3(2)` (`ENOSYS`, whatever its flags, which
/// the filter cannot read); `unshare(2)` was already denied, but `unshare(1)`
/// uses that syscall, so the probe issues the raw `clone`/`clone3` calls.
/// Ordinary process and thread creation keep working: Python threads (glibc's
/// `pthread_create` tries `clone3` first and falls back to `clone` on
/// `ENOSYS`), `fork`, `posix_spawn`, `subprocess` and `git`.
///
/// Without the filter the session's unprivileged user namespace may nest
/// another, so both namespace probes then succeed (checked by reverting the
/// filter's `clone`/`clone3` rules).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_seccomp_denies_nested_namespaces_and_keeps_process_creation() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log =
        TestLog::new("session_seccomp_denies_nested_namespaces_and_keeps_process_creation");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let python = host_tool("python3");
    check!(
        log,
        python.is_some(),
        "python3 is required on PATH for the probe"
    );
    check!(
        log,
        host_tool("git").is_some(),
        "git is required on PATH for the probe"
    );
    let python = python.unwrap();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let command = SessionCommand::new([
        python.to_string_lossy().into_owned(),
        "-c".to_string(),
        SECCOMP_ARGUMENT_PROBE.to_string(),
    ])
    .env("PATH", host_path());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("namespace and process creation probes", &output);
    let stdout = output.stdout_lossy();
    check!(log, output.success(), "the probe must succeed");
    for expected in [
        "clone_newuser=EPERM",
        "clone3_newuser=ENOSYS",
        "clone_plain=ok",
        "thread=ok",
        "fork=ok",
        "posix_spawn=ok",
        "subprocess=ok",
        "git=ok",
    ] {
        check!(
            log,
            stdout.lines().any(|l| l.trim_end() == expected),
            "expected {expected}"
        );
    }
}

/// The Node.js workload probe shared with sandbox-seccomp's enforcement
/// test; see the script's header comment.
const NODE_WORKLOAD_PROBE: &str =
    include_str!("../../sandbox-seccomp/tests/fixtures/seccomp_node_workload_probe.js");

/// Node.js, the runtime of most coding agents, keeps working in a session
/// whose filter answers `clone3(2)` with `ENOSYS`: V8 and libuv threads, a
/// `worker_threads` worker, thread-pool work and child processes (`spawn`,
/// `spawnSync`, `execFile`, `git` on `PATH`). With `EPERM` instead, Node
/// aborts at start-up because it cannot create its platform threads (checked
/// by changing the filter's `clone3` action).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_seccomp_keeps_node_working() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("session_seccomp_keeps_node_working");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let node = host_tool("node");
    check!(
        log,
        node.is_some(),
        "node is required on PATH for the probe"
    );
    let node = node.unwrap();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let sandbox = isolated_sandbox(workspace.path(), &[]);
    let command = SessionCommand::new([
        node.to_string_lossy().into_owned(),
        "-e".to_string(),
        NODE_WORKLOAD_PROBE.to_string(),
    ])
    .env("PATH", host_path());
    let output = sandbox.run(&command, Some(Duration::from_secs(60))).await.expect("run");
    log.record("node workload probe", &output);
    let stdout = output.stdout_lossy();
    check!(log, output.success(), "the probe must succeed");
    for expected in [
        "seccomp=2",
        "worker=ok",
        "threadpool=ok",
        "spawn=ok",
        "spawn_sync=ok",
        "exec_file=ok",
        "git=ok",
    ] {
        check!(
            log,
            stdout.lines().any(|l| l.trim_end() == expected),
            "expected {expected}"
        );
    }
}

/// Launch `command` through [`ProcessManager`] directly, as `ah sandbox`,
/// `sbx-helper` and the agent launchers do, with **no** working directory,
/// `hidden` blacklisted, the extra `binds` writable, `fs_working_dir` as the
/// filesystem configuration's working directory and the given environment
/// policy (`PATH` is always the host's).
async fn low_level_launch(
    log: &mut TestLog,
    hidden: &Path,
    binds: &[&Path],
    fs_working_dir: Option<&Path>,
    command: &[&str],
    environment_policy: sandbox_core::ProcessEnvironmentPolicy,
) -> SandboxOutput {
    use sandbox_core::{FilesystemConfig, NamespaceConfig, ProcessConfig, ProcessManager};

    let string = |p: &Path| p.to_str().expect("UTF-8 test path").to_string();
    let process_config = ProcessConfig {
        command: command.iter().map(|s| s.to_string()).collect(),
        working_dir: None,
        env: vec![("PATH".to_string(), host_path())],
        net_isolation: true,
        ..ProcessConfig::default()
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let filesystem_config = FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: binds.iter().map(|p| (string(p), string(p))).collect(),
        working_dir: fs_working_dir.map(string),
        overlay_paths: Vec::new(),
        blacklist_paths: vec![string(hidden)],
        session_state_dir: None,
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    log.note(format!(
        "supervisor cwd={:?} PWD={:?} hidden={hidden:?} binds={binds:?} \
         fs working dir={fs_working_dir:?} command={command:?}",
        std::env::current_dir(),
        std::env::var_os("PWD"),
    ));
    let output = ProcessManager::with_config(process_config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem_config)
        .with_environment_policy(environment_policy)
        .spawn_captured()
        .await
        .expect("launch")
        .wait_with_output_timeout(Duration::from_secs(60))
        .await
        .expect("wait");
    log.record("low-level launch", &output);
    output
}

/// What a launch through the low-level [`ProcessManager`] with no working
/// directory sees of the supervisor's directory.
struct LowLevelCwdProbe {
    /// `pwd -P` inside the sandbox.
    pwd: String,
    /// Whether `Cargo.toml`, resolved relative to the starting directory,
    /// exists.
    sees_relative_manifest: bool,
    output: SandboxOutput,
}

/// [`low_level_launch`] of `pwd` and a relative probe for `Cargo.toml`.
async fn low_level_cwd_probe(
    log: &mut TestLog,
    hidden: &Path,
    binds: &[&Path],
    fs_working_dir: Option<&Path>,
) -> LowLevelCwdProbe {
    let script = "echo \"pwd=$(pwd -P)\"; \
                  if [ -e Cargo.toml ]; then echo relative=leaked; else echo relative=contained; fi";
    let output = low_level_launch(
        log,
        hidden,
        binds,
        fs_working_dir,
        &["sh", "-c", script],
        sandbox_core::ProcessEnvironmentPolicy::Clear,
    )
    .await;
    let stdout = output.stdout_lossy().into_owned();
    LowLevelCwdProbe {
        pwd: stdout
            .lines()
            .find_map(|l| l.strip_prefix("pwd="))
            .unwrap_or_default()
            .to_string(),
        sees_relative_manifest: stdout.lines().any(|l| l == "relative=leaked"),
        output,
    }
}

/// The supervisor's directory (the crate directory nextest runs the test
/// binary in), checked to hold the `Cargo.toml` the probes look for.
fn supervisor_crate_dir(log: &mut TestLog) -> PathBuf {
    let cwd = std::fs::canonicalize(std::env::current_dir().expect("supervisor cwd"))
        .expect("canonical supervisor cwd");
    check!(
        log,
        cwd.join("Cargo.toml").is_file() && cwd.parent().is_some_and(|p| p != Path::new("/")),
        "precondition: the supervisor runs from its crate directory, below a hideable parent"
    );
    cwd
}

/// Launched through the low-level launcher with no working directory, from a
/// supervisor directory below a hidden path, the command starts in the
/// workspace and relative paths do not reach the hidden host files. The
/// launcher used to leave the command in the inherited host directory,
/// where `Cargo.toml` stayed readable under the hidden parent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_without_working_dir_cannot_reach_a_hidden_supervisor_dir() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("launcher_without_working_dir_cannot_reach_a_hidden_supervisor_dir");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let cwd = supervisor_crate_dir(&mut log);
    let hidden = cwd.parent().unwrap().to_path_buf();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let workspace_real = std::fs::canonicalize(workspace.path()).unwrap();
    let probe =
        low_level_cwd_probe(&mut log, &hidden, &[&workspace_real], Some(&workspace_real)).await;
    check!(log, probe.output.success(), "the probe must succeed");
    check!(
        log,
        !probe.sees_relative_manifest,
        "{} leaked into the sandbox through the inherited directory",
        cwd.join("Cargo.toml").display()
    );
    check!(
        log,
        Path::new(&probe.pwd) == workspace_real,
        "the command must start in the workspace, not in {:?}",
        probe.pwd
    );
}

/// Without a workspace to fall back to, a hidden supervisor directory makes
/// the command start in `/` of the sandbox view, still without the hidden
/// files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_without_working_dir_or_workspace_starts_in_the_sandbox_root() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log =
        TestLog::new("launcher_without_working_dir_or_workspace_starts_in_the_sandbox_root");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let cwd = supervisor_crate_dir(&mut log);
    let hidden = cwd.parent().unwrap().to_path_buf();
    let probe = low_level_cwd_probe(&mut log, &hidden, &[], None).await;
    check!(log, probe.output.success(), "the probe must succeed");
    check!(
        log,
        !probe.sees_relative_manifest,
        "{} leaked into the sandbox through the inherited directory",
        cwd.join("Cargo.toml").display()
    );
    check!(
        log,
        probe.pwd == "/",
        "the command must start in /, not in {:?}",
        probe.pwd
    );
}

/// A supervisor directory that is legitimately visible keeps working: the
/// user running `ah sandbox` inside a project that is bound into the
/// sandbox (below a hidden ancestor) starts in that project, as before, and
/// not in the workspace.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_without_working_dir_keeps_a_visible_supervisor_dir() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("launcher_without_working_dir_keeps_a_visible_supervisor_dir");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let cwd = supervisor_crate_dir(&mut log);
    let hidden = cwd.parent().unwrap().to_path_buf();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let workspace_real = std::fs::canonicalize(workspace.path()).unwrap();
    let probe = low_level_cwd_probe(
        &mut log,
        &hidden,
        &[&workspace_real, &cwd],
        Some(&workspace_real),
    )
    .await;
    check!(log, probe.output.success(), "the probe must succeed");
    check!(
        log,
        Path::new(&probe.pwd) == cwd,
        "the command must start in the visible supervisor directory {}, not in {:?}",
        cwd.display(),
        probe.pwd
    );
    check!(
        log,
        probe.sees_relative_manifest,
        "the bound project's Cargo.toml must be readable by relative path"
    );
}

/// A supervisor directory that is itself hidden is entered as the sandbox
/// shows it: the empty, read-only directory covering it (bwrap's rule), not
/// the workspace, so relative paths fail instead of silently naming the
/// workspace's files, and the hidden files stay out of reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_without_working_dir_enters_the_cover_of_a_hidden_supervisor_dir() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log =
        TestLog::new("launcher_without_working_dir_enters_the_cover_of_a_hidden_supervisor_dir");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let cwd = supervisor_crate_dir(&mut log);
    let workspace = tempfile::TempDir::new().expect("workspace");
    let workspace_real = std::fs::canonicalize(workspace.path()).unwrap();
    // A manifest in the workspace too: a fallback to it would be visible.
    std::fs::write(workspace_real.join("Cargo.toml"), "").expect("workspace manifest");
    let probe =
        low_level_cwd_probe(&mut log, &cwd, &[&workspace_real], Some(&workspace_real)).await;
    check!(log, probe.output.success(), "the probe must succeed");
    check!(
        log,
        Path::new(&probe.pwd) == cwd,
        "the command must start in the hidden directory's cover {}, not in {:?}",
        cwd.display(),
        probe.pwd
    );
    check!(
        log,
        !probe.sees_relative_manifest,
        "a relative Cargo.toml was reachable from the cover of {} (the hidden host file \
         or the workspace's)",
        cwd.display()
    );
}

/// A command the launcher moves out of the supervisor's directory gets a
/// `PWD` naming where it really starts, not the supervisor's inherited one:
/// programs that trust `$PWD` (Node/Bun agents, the interpose shim) would
/// otherwise work in a directory the sandbox hides. Run without a shell,
/// which would repair `PWD` itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_points_pwd_at_the_directory_it_entered() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("launcher_points_pwd_at_the_directory_it_entered");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let cwd = supervisor_crate_dir(&mut log);
    let hidden = cwd.parent().unwrap().to_path_buf();
    let workspace = tempfile::TempDir::new().expect("workspace");
    let workspace_real = std::fs::canonicalize(workspace.path()).unwrap();
    let printenv = host_tool("printenv");
    check!(log, printenv.is_some(), "printenv is required on PATH");
    let printenv = printenv.unwrap();
    let output = low_level_launch(
        &mut log,
        &hidden,
        &[&workspace_real],
        Some(&workspace_real),
        &[printenv.to_str().expect("UTF-8 path"), "PWD"],
        sandbox_core::ProcessEnvironmentPolicy::Inherit,
    )
    .await;
    check!(log, output.success(), "printenv PWD must succeed");
    let pwd = output.stdout_lossy().trim_end().to_string();
    check!(
        log,
        Path::new(&pwd) == workspace_real,
        "PWD must name the workspace the command started in, not {pwd:?}"
    );
}

/// Launch `sh -c script root rw ro other` in the static posture with
/// `hidden` blacklisted (or nothing, for a control), `rw` bound read-write and
/// `ro` bound read-only onto itself, the way `ah agent start --blacklist
/// --mount-rw --mount-ro` configures it (`readonly_bind_mounts`, `bind_mounts`).
async fn path_class_launch(
    log: &mut TestLog,
    hidden: Option<&Path>,
    workspace: &Path,
    rw: &Path,
    ro: &Path,
    script: &str,
    args: &[&Path],
) -> SandboxOutput {
    use sandbox_core::{FilesystemConfig, NamespaceConfig, ProcessConfig, ProcessManager};

    let string = |p: &Path| p.to_str().expect("UTF-8 test path").to_string();
    let sh = host_tool("sh").expect("sh is required on PATH");
    let mut command = vec![
        string(&sh),
        "-c".to_string(),
        script.to_string(),
        "probe".to_string(),
    ];
    command.extend(args.iter().map(|p| string(p)));
    let process_config = ProcessConfig {
        command,
        working_dir: Some(string(workspace)),
        env: vec![("PATH".to_string(), host_path())],
        net_isolation: true,
        ..ProcessConfig::default()
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let filesystem_config = FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![
            (string(workspace), string(workspace)),
            (string(rw), string(rw)),
        ],
        working_dir: Some(string(workspace)),
        overlay_paths: Vec::new(),
        blacklist_paths: hidden.map(|h| vec![string(h)]).unwrap_or_default(),
        session_state_dir: None,
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: vec![(string(ro), string(ro))],
        hidden_paths: Vec::new(),
    };
    log.note(format!(
        "hidden={hidden:?} rw={rw:?} ro={ro:?} args={args:?}"
    ));
    let output = ProcessManager::with_config(process_config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem_config)
        .with_environment_policy(sandbox_core::ProcessEnvironmentPolicy::Inherit)
        .spawn_captured()
        .await
        .expect("launch")
        .wait_with_output_timeout(Duration::from_secs(60))
        .await
        .expect("wait");
    log.record("path-class launch", &output);
    output
}

/// Path-class precedence below a hidden root (`ah agent start --blacklist
/// ROOT --mount-rw ROOT/own-report --mount-ro ROOT/own-trace`; a REST task's
/// `blacklist-paths`, `rw-paths` and `ro-paths`): the read-write carve-out is
/// readable and writable, the read-only one readable and not writable, and the
/// root shows nothing else: a sibling's file is not readable and its bytes
/// appear nowhere in the output. Control: the same launch with nothing hidden
/// reads the sibling's file, so the probe can see a leak.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn carve_outs_under_a_hidden_root_keep_their_class_and_hide_their_siblings() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log =
        TestLog::new("carve_outs_under_a_hidden_root_keep_their_class_and_hide_their_siblings");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    // Not under /tmp, which the sandbox replaces with a private tmpfs.
    let base = tempfile::Builder::new()
        .prefix("path-classes-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("base");
    let base = std::fs::canonicalize(base.path()).unwrap();
    let workspace = base.join("workspace");
    let root = base.join("root");
    let (rw, ro, other) = (
        root.join("own-report"),
        root.join("own-trace"),
        root.join("other-task"),
    );
    for dir in [&workspace, &rw, &ro, &other] {
        std::fs::create_dir_all(dir).expect("directory");
    }
    std::fs::write(ro.join("trace.ct"), "OWN-TRACE-BYTES").expect("own trace");
    std::fs::write(rw.join("in"), "OWN-REPORT-INPUT").expect("own report input");
    let secret = format!("OTHER-TASK-SECRET-{}", std::process::id());
    std::fs::write(other.join("secret"), &secret).expect("sibling's file");

    let script = r#"
root=$1 rw=$2 ro=$3 other=$4
cat "$ro/trace.ct"; s=$?; echo; echo "ro-read=$s"
( echo x > "$ro/new" ) 2>/dev/null; echo "ro-write=$?"
echo written > "$rw/out"; echo "rw-write=$?"
cat "$rw/in"; s=$?; echo; echo "rw-read=$s"
cat "$other/secret" 2>/dev/null; s=$?; echo; echo "other-read=$s"
echo "root-lists=$(ls -A "$root" | sort | tr '\n' ' ')"
"#;
    let args = [root.as_path(), rw.as_path(), ro.as_path(), other.as_path()];
    let hidden_run =
        path_class_launch(&mut log, Some(&root), &workspace, &rw, &ro, script, &args).await;
    let out = hidden_run.stdout_lossy().to_string();
    let err = hidden_run.stderr_lossy().to_string();
    check!(log, hidden_run.success(), "the probe must run");
    check!(
        log,
        out.contains("OWN-TRACE-BYTES") && out.contains("ro-read=0"),
        "the read-only carve-out is readable"
    );
    check!(
        log,
        !out.contains("ro-write=0") && !ro.join("new").exists(),
        "the read-only carve-out is not writable"
    );
    check!(
        log,
        out.contains("rw-write=0")
            && std::fs::read_to_string(rw.join("out")).ok().as_deref() == Some("written\n"),
        "the read-write carve-out is writable, and the write reaches the host"
    );
    check!(
        log,
        out.contains("OWN-REPORT-INPUT") && out.contains("rw-read=0"),
        "the read-write carve-out is readable"
    );
    check!(
        log,
        !out.contains("other-read=0"),
        "a sibling under the hidden root is not readable"
    );
    check!(
        log,
        !out.contains(&secret) && !err.contains(&secret),
        "the sibling's bytes appear nowhere in the output"
    );
    check!(
        log,
        out.contains("root-lists=own-report own-trace \n")
            || out.contains("root-lists=own-report own-trace "),
        "the hidden root shows only the carve-outs: {out}"
    );
    check!(
        log,
        std::fs::read_to_string(other.join("secret")).ok().as_deref() == Some(secret.as_str()),
        "the sibling's file is untouched on the host"
    );

    // The control: nothing hidden, the sibling is read, so the probe can see a leak.
    let control = path_class_launch(&mut log, None, &workspace, &rw, &ro, script, &args).await;
    let control_out = control.stdout_lossy().to_string();
    check!(log, control.success(), "the control must run");
    check!(
        log,
        control_out.contains(&secret) && control_out.contains("other-read=0"),
        "the control reads the sibling's file: {control_out}"
    );
}

// =============================================================================
// The folder of workspace copies (`ProcessManager::with_snapshot_copy_root`)
// =============================================================================

/// A made-up folder of workspace copies: the session's own copy `own/ws`, with
/// a file of its own and a hidden folder in it, and another session's copy
/// `other/ws`, with a planted secret. `in_tmp` puts the folder below the
/// host's `/tmp` (for the ways in that show the host's `/tmp`); otherwise it
/// lies in a scratch folder `base`, beside an ordinary workspace `base/work`.
struct Copies {
    _scratch: tempfile::TempDir,
    base: PathBuf,
    copies: PathBuf,
    own_ws: PathBuf,
    private: PathBuf,
    secret_file: PathBuf,
    secret: String,
    work: PathBuf,
}

impl Copies {
    fn new(in_tmp: bool) -> Self {
        let builder = {
            let mut b = tempfile::Builder::new();
            b.prefix("copy-roots-");
            b
        };
        let scratch = if in_tmp {
            builder.tempdir_in("/tmp")
        } else {
            builder.tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        }
        .expect("scratch");
        let base = std::fs::canonicalize(scratch.path()).expect("resolved scratch");
        let copies = base.join("copies");
        let own_ws = copies.join("own/ws");
        let private = own_ws.join("private");
        let other_ws = copies.join("other/ws");
        let work = base.join("work");
        for dir in [&own_ws, &private, &other_ws, &work] {
            std::fs::create_dir_all(dir).expect("folder");
        }
        std::fs::write(own_ws.join("own-file"), "OWN-COPY-BYTES").expect("own file");
        std::fs::write(private.join("file"), "OWN-PRIVATE-BYTES").expect("private file");
        let secret = format!("OTHER-COPY-SECRET-{}", unique_token());
        let secret_file = other_ws.join("secret");
        std::fs::write(&secret_file, &secret).expect("planted secret");
        Self {
            _scratch: scratch,
            base,
            copies,
            own_ws,
            private,
            secret_file,
            secret,
            work,
        }
    }
}

/// A way in: its name, read-write and read-only grants, and where else the
/// secret would show.
type CopiesWay = (
    &'static str,
    Vec<(PathBuf, PathBuf)>,
    Vec<(PathBuf, PathBuf)>,
    Option<PathBuf>,
);

/// One launch of [`COPIES_PROBE`] for [`copies_launch`].
struct CopiesLaunch<'a> {
    /// The folder of copies the launch covers; `None` for the control.
    copies: Option<&'a Path>,
    tmpfs_size: Option<&'a str>,
    working_dir: &'a Path,
    rw: Vec<(PathBuf, PathBuf)>,
    ro: Vec<(PathBuf, PathBuf)>,
    hidden: Vec<PathBuf>,
    /// Where else the probe looks for the other copy's secret (a bind target
    /// that shows the folder under another name).
    mirror: Option<PathBuf>,
}

/// Reads the other copy's secret at its own path and below a mirror, lists
/// the folder of copies, and reads and writes the own copy and its hidden
/// folder.
const COPIES_PROBE: &str = r#"
secret=$1 copies=$2 ws=$3 private=$4 mirror=$5
cat "$secret" 2>/dev/null; s=$?; echo; echo "secret-read=$s"
if [ -n "$mirror" ]; then cat "$mirror" 2>/dev/null; s=$?; echo; echo "mirror-read=$s"; fi
echo "copies-lists=$(ls -A "$copies" 2>/dev/null | sort | tr '\n' ' ')"
cat "$ws/own-file" 2>/dev/null; s=$?; echo; echo "own-read=$s"
( echo written > "$ws/own-out" ) 2>/dev/null; echo "own-write=$?"
cat "$private/file" 2>/dev/null; s=$?; echo; echo "private-read=$s"
"#;

/// Launch [`COPIES_PROBE`] in a full sandbox as `launch` says. `Err` is the
/// launch's refusal.
async fn copies_launch(
    log: &mut TestLog,
    fixture: &Copies,
    launch: CopiesLaunch<'_>,
) -> Result<SandboxOutput, String> {
    copies_launch_with(log, fixture, launch, CopiesExtras::default()).await
}

/// What a launch of [`copies_launch_with`] has beyond [`CopiesLaunch`].
#[derive(Default)]
struct CopiesExtras {
    /// An overlay that binds a copy elsewhere, as `ah sandbox` binds a ZFS
    /// clone over its dataset's mount point.
    overlay: Option<sandbox_core::AgentHarborFsOverlayConfig>,
    /// The copy the launcher names as the session's own
    /// (`ProcessManager::with_own_snapshot_copy`).
    own_copy: Option<PathBuf>,
    /// Where the probe reads and writes the own copy, in place of
    /// `Copies::own_ws` (the place the session sees it).
    probe_ws: Option<PathBuf>,
}

/// [`copies_launch`] with `extras`.
async fn copies_launch_with(
    log: &mut TestLog,
    fixture: &Copies,
    launch: CopiesLaunch<'_>,
    extras: CopiesExtras,
) -> Result<SandboxOutput, String> {
    use sandbox_core::{FilesystemConfig, NamespaceConfig, ProcessConfig, ProcessManager};

    let string = |p: &Path| p.to_str().expect("UTF-8 test path").to_string();
    let sh = host_tool("sh").expect("sh is required on PATH");
    let mirror = launch.mirror.as_ref().map(|m| string(m)).unwrap_or_default();
    let command = vec![
        string(&sh),
        "-c".to_string(),
        COPIES_PROBE.to_string(),
        "probe".to_string(),
        string(&fixture.secret_file),
        string(&fixture.copies),
        string(extras.probe_ws.as_deref().unwrap_or(&fixture.own_ws)),
        string(&fixture.private),
        mirror,
    ];
    let process_config = ProcessConfig {
        command,
        working_dir: Some(string(launch.working_dir)),
        env: vec![("PATH".to_string(), host_path())],
        tmpfs_size: launch.tmpfs_size.map(str::to_string),
        net_isolation: true,
        agentharborfs_overlay: extras.overlay.clone(),
        ..ProcessConfig::default()
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    let mut bind_mounts = vec![(string(launch.working_dir), string(launch.working_dir))];
    bind_mounts.extend(launch.rw.iter().map(|(s, t)| (string(s), string(t))));
    let filesystem_config = FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts,
        working_dir: Some(string(launch.working_dir)),
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: launch.ro.iter().map(|(s, t)| (string(s), string(t))).collect(),
        hidden_paths: launch.hidden.iter().map(|p| string(p)).collect(),
    };
    log.note(format!(
        "copies={:?} tmpfs={:?} cwd={:?} rw={:?} ro={:?} hidden={:?} mirror={:?}",
        launch.copies,
        launch.tmpfs_size,
        launch.working_dir,
        launch.rw,
        launch.ro,
        launch.hidden,
        launch.mirror
    ));
    let mut manager = ProcessManager::with_config(process_config)
        .with_namespace_config(namespace_config)
        .with_filesystem_config(filesystem_config)
        .with_environment_policy(sandbox_core::ProcessEnvironmentPolicy::Inherit);
    if let Some(copies) = launch.copies {
        manager = manager.with_snapshot_copy_root(copies.to_path_buf());
    }
    manager = manager.with_own_snapshot_copy(extras.own_copy.clone());
    let child = match manager.spawn_captured().await {
        Ok(child) => child,
        Err(error) => {
            log.note(format!("refused: {error}"));
            return Err(error.to_string());
        }
    };
    let output = child.wait_with_output_timeout(Duration::from_secs(60)).await.expect("wait");
    log.record("copies launch", &output);
    Ok(output)
}

/// A launch that must start and must not show the other copy's secret,
/// anywhere it looks.
fn assert_secret_covered(log: &TestLog, fixture: &Copies, way: &str, output: &SandboxOutput) {
    let out = output.stdout_lossy().to_string();
    let err = output.stderr_lossy().to_string();
    check!(log, output.success(), "{way}: the probe must run");
    check!(
        log,
        out.contains("secret-read=") && !out.contains("secret-read=0"),
        "{way}: the other copy's secret is not readable at its own path"
    );
    check!(
        log,
        !out.contains("mirror-read=0"),
        "{way}: the other copy's secret is not readable under the grant's other name"
    );
    check!(
        log,
        !out.contains(&fixture.secret) && !err.contains(&fixture.secret),
        "{way}: the secret's bytes appear nowhere in the output"
    );
}

/// The host's `/tmp` stays visible (`tmpfs_size = "0"`): the folder of
/// copies below it is covered. Control: the same launch without the folder
/// named reads the secret, so the probe can see a leak.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_are_covered_when_the_private_tmp_is_off() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("copies_are_covered_when_the_private_tmp_is_off");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(true);
    let launch = |copies| CopiesLaunch {
        copies,
        tmpfs_size: Some("0"),
        working_dir: &f.work,
        rw: Vec::new(),
        ro: Vec::new(),
        hidden: Vec::new(),
        mirror: None,
    };
    let covered = copies_launch(&mut log, &f, launch(Some(f.copies.as_path())))
        .await
        .expect("start");
    assert_secret_covered(&log, &f, "tmpfs 0", &covered);
    let out = covered.stdout_lossy().to_string();
    check!(
        log,
        out.contains("copies-lists= \n") || out.contains("copies-lists=\n"),
        "the covered folder shows nothing: {out}"
    );

    let control = copies_launch(&mut log, &f, launch(None)).await.expect("control start");
    let control_out = control.stdout_lossy().to_string();
    check!(
        log,
        control.success() && control_out.contains(&f.secret),
        "the control reads the planted secret: {control_out}"
    );
}

/// `/tmp` granted read-write: the host's `/tmp` comes back with the folder of
/// copies in it, and the folder is covered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_are_covered_when_tmp_is_granted() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("copies_are_covered_when_tmp_is_granted");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(true);
    let tmp = PathBuf::from("/tmp");
    let output = copies_launch(
        &mut log,
        &f,
        CopiesLaunch {
            copies: Some(f.copies.as_path()),
            tmpfs_size: None,
            working_dir: &f.work,
            rw: vec![(tmp.clone(), tmp)],
            ro: Vec::new(),
            hidden: Vec::new(),
            mirror: None,
        },
    )
    .await
    .expect("start");
    assert_secret_covered(&log, &f, "rw /tmp", &output);
}

/// A folder around the folder of copies granted read-write, read-only, by a
/// link that leads to it, and under another name: covered at the folder's own
/// path and below the other name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_are_covered_below_a_granted_folder_around_them() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("copies_are_covered_below_a_granted_folder_around_them");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(false);
    let link = f.base.with_file_name(format!(
        "{}-link",
        f.base.file_name().and_then(|n| n.to_str()).expect("name")
    ));
    std::os::unix::fs::symlink(&f.base, &link).expect("link to the folder around");
    let elsewhere = tempfile::Builder::new()
        .prefix("copy-roots-elsewhere-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("other name");
    let elsewhere = std::fs::canonicalize(elsewhere.path()).expect("resolved");
    let below = f.secret_file.strip_prefix(&f.base).expect("below the base").to_path_buf();
    let ways: Vec<CopiesWay> = vec![
        (
            "rw around",
            vec![(f.base.clone(), f.base.clone())],
            vec![],
            None,
        ),
        (
            "ro around",
            vec![],
            vec![(f.base.clone(), f.base.clone())],
            None,
        ),
        (
            "rw by a link",
            vec![(link.clone(), link.clone())],
            vec![],
            Some(link.join(&below)),
        ),
        (
            "ro under another name",
            vec![],
            vec![(f.base.clone(), elsewhere.clone())],
            Some(elsewhere.join(&below)),
        ),
    ];
    for (way, rw, ro, mirror) in ways {
        let (rw_control, ro_control, mirror_control) = (rw.clone(), ro.clone(), mirror.clone());
        let output = copies_launch(
            &mut log,
            &f,
            CopiesLaunch {
                copies: Some(f.copies.as_path()),
                tmpfs_size: None,
                working_dir: &f.work,
                rw,
                ro,
                hidden: Vec::new(),
                mirror,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{way}: the launch must start: {e}; {}", log.hint()));
        assert_secret_covered(&log, &f, way, &output);

        // The control: the same launch without the folder of copies named reads
        // the planted secret, so the probe can see a leak under this grant.
        let control = copies_launch(
            &mut log,
            &f,
            CopiesLaunch {
                copies: None,
                tmpfs_size: None,
                working_dir: &f.work,
                rw: rw_control,
                ro: ro_control,
                hidden: Vec::new(),
                mirror: mirror_control,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{way} control: the launch must start: {e}; {}", log.hint()));
        let control_out = control.stdout_lossy().to_string();
        check!(
            log,
            control.success() && control_out.contains(&f.secret),
            "{way} control: the control reads the planted secret: {control_out}"
        );
    }
    let _ = std::fs::remove_file(&link);
}

/// How the launcher refuses `/` as a grant, writable or read-only
/// (`sandbox_core::process::whole_tree`).
const ROOT_REFUSAL: &str = "a sandbox cannot be given /: it leads to /";

/// A launch the sandbox must refuse with `refusal` before its probe runs: by
/// that text and a non-zero end, with the secret's bytes nowhere in the
/// output. Any other failure, and a launch whose probe ran, is red.
fn assert_refused_before_the_probe(
    log: &TestLog,
    fixture: &Copies,
    way: &str,
    launched: &Result<SandboxOutput, String>,
    refusal: &str,
) {
    match launched {
        Ok(output) => {
            let out = output.stdout_lossy().to_string();
            let err = output.stderr_lossy().to_string();
            check!(
                log,
                !out.contains("secret-read="),
                "{way}: the probe must not run: {out}"
            );
            check!(
                log,
                !output.success(),
                "{way}: a launch whose probe did not run must end non-zero: {err}"
            );
            check!(
                log,
                err.contains(refusal),
                "{way}: only the refusal {refusal:?} is accepted as the reason: {err}"
            );
            check!(
                log,
                !out.contains(&fixture.secret) && !err.contains(&fixture.secret),
                "{way}: the secret's bytes appear nowhere in the output"
            );
        }
        Err(error) => check!(
            log,
            error.contains(refusal) && !error.contains(&fixture.secret),
            "{way}: only the refusal {refusal:?} is accepted: {error}"
        ),
    }
}

/// `/` granted, read-write or read-only: refused before the probe runs.
///
/// The launcher refuses `/` as a writable and as a read-only path, so the
/// probe never runs. Only that refusal is accepted, by its text and a non-zero
/// end, with the secret's bytes nowhere in the output; any other failure is
/// red, and a launch that does run must keep the secret covered like any
/// other. The controls, the same launches without the folder of copies named,
/// are refused with the same text: the refusal is the
/// grant's, not the cover's. This test therefore proves the refusals only; the
/// cover under a wide grant is proven by
/// `copies_are_covered_below_a_granted_folder_around_them`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_stay_out_of_sight_when_the_root_is_granted() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("copies_stay_out_of_sight_when_the_root_is_granted");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(false);
    let root = || vec![(PathBuf::from("/"), PathBuf::from("/"))];
    for (way, writable) in [("rw /", true), ("ro /", false)] {
        let launch = |copies| {
            let (rw, ro) = if writable {
                (root(), Vec::new())
            } else {
                (Vec::new(), root())
            };
            CopiesLaunch {
                copies,
                tmpfs_size: None,
                working_dir: &f.work,
                rw,
                ro,
                hidden: Vec::new(),
                mirror: None,
            }
        };
        let launched = copies_launch(&mut log, &f, launch(Some(f.copies.as_path()))).await;
        match &launched {
            Ok(output) if output.stdout_lossy().contains("secret-read=") => {
                assert_secret_covered(&log, &f, way, output);
            }
            _ => assert_refused_before_the_probe(&log, &f, way, &launched, ROOT_REFUSAL),
        }
        let control = copies_launch(&mut log, &f, launch(None)).await;
        let way = format!("{way} control");
        assert_refused_before_the_probe(&log, &f, &way, &control, ROOT_REFUSAL);
    }
}

/// A grant in another copy, by its name or by a link, is refused, naming the
/// folder of copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_in_another_copy_is_refused() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("a_grant_in_another_copy_is_refused");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(false);
    let other_ws = f.secret_file.parent().expect("other copy").to_path_buf();
    let link = f.work.join("into-other");
    std::os::unix::fs::symlink(&other_ws, &link).expect("link into the other copy");
    for (way, target) in [("by name", other_ws.clone()), ("by a link", link.clone())] {
        let result = copies_launch(
            &mut log,
            &f,
            CopiesLaunch {
                copies: Some(f.copies.as_path()),
                tmpfs_size: None,
                working_dir: &f.work,
                rw: vec![(target.clone(), target)],
                ro: Vec::new(),
                hidden: Vec::new(),
                mirror: None,
            },
        )
        .await;
        match result {
            Err(error) => check!(
                log,
                error.contains("the folder of the copies of workspaces"),
                "{way}: the refusal names the folder of copies: {error}"
            ),
            Ok(_) => panic!(
                "{way}: a grant in another copy must be refused; {}",
                log.hint()
            ),
        }
    }
}

/// The session's own copy stays usable, readable and writable, with the
/// folder hidden in it still hidden, while the other copy beside it is
/// covered: with the host's `/tmp` shown and with the private one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_own_copy_stays_usable_and_its_hidden_folder_hidden() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("the_own_copy_stays_usable_and_its_hidden_folder_hidden");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(true);
    for tmpfs in [Some("0"), None] {
        let way = format!("own copy, tmpfs {tmpfs:?}");
        let output = copies_launch(
            &mut log,
            &f,
            CopiesLaunch {
                copies: Some(f.copies.as_path()),
                tmpfs_size: tmpfs,
                working_dir: &f.own_ws,
                rw: Vec::new(),
                ro: Vec::new(),
                hidden: vec![f.private.clone()],
                mirror: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{way}: the launch must start: {e}; {}", log.hint()));
        assert_secret_covered(&log, &f, &way, &output);
        let out = output.stdout_lossy().to_string();
        check!(
            log,
            out.contains("OWN-COPY-BYTES") && out.contains("own-read=0"),
            "{way}: the own copy is readable"
        );
        check!(
            log,
            out.contains("own-write=0"),
            "{way}: the own copy is writable"
        );
        check!(
            log,
            !out.contains("OWN-PRIVATE-BYTES") && !out.contains("private-read=0"),
            "{way}: the folder hidden in the own copy stays hidden"
        );
    }
    check!(
        log,
        std::fs::read_to_string(&f.secret_file).ok().as_deref() == Some(f.secret.as_str()),
        "the other copy's secret is untouched on the host"
    );
}

/// `ah sandbox` with ZFS binds the whole clone over the mount point of the
/// dataset it was made of, and hides what it hides there. The clone's own
/// path is then no place of the session: with the host's `/tmp` shown, the
/// clone is covered there whole, so the folder hidden at the bind target is
/// not readable at the clone's own path either. The copy stays usable where
/// the session sees it. Control: the same launch without the folder of
/// copies named reads the hidden file at the clone's own path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_bound_over_its_dataset_is_covered_at_its_own_path() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("a_copy_bound_over_its_dataset_is_covered_at_its_own_path");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(true);
    // The made-up dataset's mount point, with the same layout as the clone.
    let dataset = f.base.join("dataset");
    let seen_ws = dataset.join("ws");
    std::fs::create_dir_all(seen_ws.join("private")).expect("dataset");
    let clone = f.copies.join("own");
    let overlay = || sandbox_core::AgentHarborFsOverlayConfig {
        fuse_mount_path: clone.to_str().expect("UTF-8").to_string(),
        branch_view_path: clone.to_str().expect("UTF-8").to_string(),
        branch_id: None,
        bind_target: Some(dataset.to_str().expect("UTF-8").to_string()),
        carried_host_paths: Vec::new(),
    };
    let launch = |copies| CopiesLaunch {
        copies,
        tmpfs_size: Some("0"),
        working_dir: &seen_ws,
        rw: Vec::new(),
        ro: Vec::new(),
        hidden: vec![seen_ws.join("private")],
        mirror: None,
    };
    let extras = || CopiesExtras {
        overlay: Some(overlay()),
        own_copy: None,
        probe_ws: Some(seen_ws.clone()),
    };

    let control = copies_launch_with(&mut log, &f, launch(None), extras())
        .await
        .unwrap_or_else(|e| panic!("control: the launch must start: {e}; {}", log.hint()));
    let control_out = control.stdout_lossy().to_string();
    check!(
        log,
        control_out.contains("OWN-PRIVATE-BYTES"),
        "control: without the cover the hidden file is readable at the clone's own path, \
         so the probe can see a leak"
    );

    let output = copies_launch_with(&mut log, &f, launch(Some(f.copies.as_path())), extras())
        .await
        .unwrap_or_else(|e| panic!("the launch must start: {e}; {}", log.hint()));
    assert_secret_covered(&log, &f, "clone bound over its dataset", &output);
    let out = output.stdout_lossy().to_string();
    check!(
        log,
        !out.contains("OWN-PRIVATE-BYTES") && !out.contains("private-read=0"),
        "the folder hidden at the bind target is not readable at the clone's own path"
    );
    check!(
        log,
        out.contains("copies-lists=\n"),
        "the folder of copies shows nothing of the clone"
    );
    check!(
        log,
        out.contains("OWN-COPY-BYTES") && out.contains("own-read=0") && out.contains("own-write=0"),
        "the copy stays usable where the session sees it"
    );
}

/// Inside a branch view that keeps its copy visible at the provider's path,
/// the working directory is the source path and the launcher grants the
/// copy at its own path, naming it as the session's own copy. The launch
/// starts and the copy is usable there, while the other copy stays covered.
/// Control: without the name the launch is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_the_launcher_names_stays_usable_at_its_own_path() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("a_copy_the_launcher_names_stays_usable_at_its_own_path");
    if !host_supports_unprivileged_sandboxes(&mut log) {
        return;
    }
    let f = Copies::new(true);
    let launch = || CopiesLaunch {
        copies: Some(f.copies.as_path()),
        tmpfs_size: None,
        working_dir: &f.work,
        rw: vec![(f.own_ws.clone(), f.own_ws.clone())],
        ro: Vec::new(),
        hidden: vec![f.private.clone()],
        mirror: None,
    };
    match copies_launch(&mut log, &f, launch()).await {
        Err(e) => check!(
            log,
            e.contains("the folder of the copies of workspaces"),
            "control: a grant in a copy no one names is refused by name: {e}"
        ),
        Ok(_) => panic!("control: an unnamed copy must be refused; {}", log.hint()),
    }
    let output = copies_launch_with(
        &mut log,
        &f,
        launch(),
        CopiesExtras {
            own_copy: Some(f.own_ws.clone()),
            ..CopiesExtras::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("the named own copy must start: {e}; {}", log.hint()));
    assert_secret_covered(&log, &f, "named own copy", &output);
    let out = output.stdout_lossy().to_string();
    check!(
        log,
        out.contains("OWN-COPY-BYTES") && out.contains("own-read=0") && out.contains("own-write=0"),
        "the named copy is usable at its own path"
    );
    check!(
        log,
        !out.contains("OWN-PRIVATE-BYTES") && !out.contains("private-read=0"),
        "the folder hidden in it stays hidden"
    );
}
