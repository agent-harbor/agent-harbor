// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Daemon-mediated FUSE passthrough integration test.
//!
//! The harness owns its daemon, socket, runtime directory, mount, backing
//! store, process groups, and logs. It never discovers or reconfigures a
//! developer's long-lived daemon. The functional workload always runs. The
//! Linux passthrough ioctl assertion is recorded as unavailable only when the
//! test-owned FUSE host genuinely lacks `CAP_SYS_ADMIN`; the workload still
//! proves that the daemon survives the kernel's expected `EPERM` fallback.

#![allow(clippy::disallowed_methods)]

#[cfg(all(feature = "fuse", target_os = "linux"))]
mod fuse_tests {
    use ah_fs_snapshots_daemon::client::{
        AgentHarborFsFuseBackstore, AgentHarborFsFuseMountRequest, AgentHarborFsHostFsBackstore,
        AgentHarborFsMaterializationMode, DaemonClient,
    };
    use ah_process_output::ReliableWaitWithOutput;
    use std::fs::{self, File, OpenOptions};
    use std::io::Write as _;
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use tempfile::TempDir;

    const DEFAULT_BRANCH: &str = "0000000000000000";
    const POLL_INTERVAL: Duration = Duration::from_millis(25);
    const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
    const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
    // Linux UAPI: include/uapi/linux/capability.h.
    const CAP_SYS_ADMIN: u32 = 21;

    type TestResult<T = ()> = Result<T, String>;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn create() -> TestResult<Self> {
            let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| "crate manifest directory has no workspace root".to_string())?;
            // Honor CARGO_TARGET_DIR (relative values resolve against the
            // workspace root) so a relocated build directory still collects logs.
            let target_root = match std::env::var_os("CARGO_TARGET_DIR") {
                Some(dir) => {
                    let path = PathBuf::from(dir);
                    if path.is_absolute() {
                        path
                    } else {
                        workspace_root.join(path)
                    }
                }
                None => workspace_root.join("target"),
            };
            let directory = target_root.join("test-logs/agentharborfs-fuse-host");
            fs::create_dir_all(&directory).map_err(|error| {
                format!("create test log directory {}: {error}", directory.display())
            })?;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| format!("system clock predates UNIX_EPOCH: {error}"))?
                .as_nanos();
            let path = directory.join(format!(
                "daemon-passthrough-{}-{nanos}.log",
                std::process::id()
            ));
            let file =
                OpenOptions::new().create_new(true).append(true).open(&path).map_err(|error| {
                    format!("create unique test log {}: {error}", path.display())
                })?;
            Ok(Self { path, file })
        }

        fn append(&mut self, message: impl AsRef<str>) -> TestResult {
            writeln!(self.file, "{}", message.as_ref())
                .map_err(|error| format!("append test log {}: {error}", self.path.display()))
        }

        fn child_writer(&self) -> TestResult<File> {
            OpenOptions::new()
                .append(true)
                .open(&self.path)
                .map_err(|error| format!("open child log {}: {error}", self.path.display()))
        }

        fn append_artifact(&mut self, label: &str, path: &Path) -> TestResult {
            let contents = fs::read_to_string(path)
                .map_err(|error| format!("read {label} {}: {error}", path.display()))?;
            self.append(format!("\n--- {label}: {} ---\n{contents}", path.display()))
        }
    }

    struct IsolatedDaemonMount {
        _root: TempDir,
        client: DaemonClient,
        daemon: Option<Child>,
        daemon_group: libc::pid_t,
        fuse_group: Option<libc::pid_t>,
        mount_path: PathBuf,
        fuse_log_path: PathBuf,
        fuse_has_sys_admin: bool,
        cleanly_stopped: bool,
    }

    impl IsolatedDaemonMount {
        fn new(log: &mut TestLog) -> TestResult<Self> {
            let daemon_bin = workspace_binary("CARGO_BIN_EXE_ah-fs-snapshots-daemon")?;
            let fuse_bin = PathBuf::from(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"));
            require_executable(&fuse_bin, "Cargo-provided FUSE host")?;

            let root = tempfile::Builder::new()
                .prefix("agentharborfs-daemon-passthrough-")
                .tempdir()
                .map_err(|error| format!("create isolated test root: {error}"))?;
            let socket_path = root.path().join("daemon.sock");
            let runtime_path = root.path().join("fuse-runtime");
            // The daemon serves a mount point only strictly beneath the
            // caller's per-user root `<base>/<uid>/`, which it makes; the base
            // is the test's own and writable by no one else.
            let user_root_base = root.path().join("run");
            // SAFETY: geteuid has no preconditions and cannot fail.
            let uid = unsafe { libc::geteuid() };
            let mount_path = user_root_base.join(uid.to_string()).join("fuse-mount");
            let backing_path = root.path().join("backing");
            for directory in [&runtime_path, &user_root_base, &backing_path] {
                fs::create_dir_all(directory)
                    .map_err(|error| format!("create {}: {error}", directory.display()))?;
            }
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&user_root_base, fs::Permissions::from_mode(0o755))
                    .map_err(|error| format!("chmod {}: {error}", user_root_base.display()))?;
            }

            log.append(format!(
                "daemon={} fuse={} root={} socket={} mount={} backing={}",
                daemon_bin.display(),
                fuse_bin.display(),
                root.path().display(),
                socket_path.display(),
                mount_path.display(),
                backing_path.display()
            ))?;

            let stdout = log.child_writer()?;
            let stderr = log.child_writer()?;
            // No `--unrestricted`: a production build of the daemon (built
            // without the `dev-test-daemon` feature) refuses to start with it,
            // and this harness makes no ZFS or Btrfs request.
            let daemon = Command::new(&daemon_bin)
                .arg("--socket-path")
                .arg(&socket_path)
                .arg("--log-level")
                .arg("info")
                // Keep daemon output in the test's durable, unique log rather
                // than a TempDir artifact that disappears during cleanup.
                .arg("--log-file")
                .arg(&log.path)
                .env("AGENTHARBORFS_FUSE_RUNTIME_DIR", &runtime_path)
                .env("AGENTHARBORFSD_USER_ROOT", &user_root_base)
                .env("AGENTHARBORFS_FUSE_HOST_BIN", &fuse_bin)
                .env_remove("AGENTHARBORFS_FUSE_PASSTHROUGH")
                .env_remove("LISTEN_FDS")
                .env_remove("LISTEN_FDNAMES")
                .env_remove("LISTEN_PID")
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr))
                .process_group(0)
                .spawn()
                .map_err(|error| format!("spawn isolated snapshots daemon: {error}"))?;
            let daemon_group = pid_to_native(daemon.id(), "daemon")?;
            let client = DaemonClient::with_socket_path(&socket_path)
                .with_io_timeout(Duration::from_secs(5));
            // Arm cleanup immediately after spawn. Every subsequent `?` must
            // tear down this test-owned process group, including readiness or
            // mount failures before a FUSE PID has been reported.
            let mut harness = Self {
                _root: root,
                client,
                daemon: Some(daemon),
                daemon_group,
                fuse_group: None,
                mount_path,
                fuse_log_path: runtime_path.join("agentharborfs-fuse-host.log"),
                fuse_has_sys_admin: false,
                cleanly_stopped: false,
            };

            wait_until(STARTUP_TIMEOUT, "isolated daemon readiness", || {
                let daemon = harness
                    .daemon
                    .as_mut()
                    .ok_or_else(|| "isolated daemon was already reaped".to_string())?;
                if let Some(status) =
                    daemon.try_wait().map_err(|error| format!("poll isolated daemon: {error}"))?
                {
                    return Err(format!("isolated daemon exited before readiness: {status}"));
                }
                if !socket_path.exists() {
                    return Ok(false);
                }
                Ok(harness.client.ping().is_ok())
            })?;

            let request = AgentHarborFsFuseMountRequest {
                mount_point: path_bytes(&harness.mount_path),
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
                allow_other: false,
                allow_root: false,
                // Direct daemon-managed mounts preserve `/dev/fuse`'s creator
                // credentials, which the passthrough ioctl checks. Cleanup is
                // explicit and bounded below, so auto-unmount is unnecessary.
                auto_unmount: false,
                writeback_cache: false,
                mount_timeout_ms: STARTUP_TIMEOUT.as_millis() as u32,
                backstore: AgentHarborFsFuseBackstore::HostFs(AgentHarborFsHostFsBackstore {
                    root: path_bytes(&backing_path),
                    prefer_native_snapshots: false,
                }),
                materialization_mode: AgentHarborFsMaterializationMode::lazy(),
            };
            let status = harness
                .client
                .mount_agentharborfs_fuse(request)
                .map_err(|error| format!("mount isolated daemon FUSE filesystem: {error}"))?;
            let fuse_pid = u32::try_from(status.pid)
                .map_err(|_| format!("FUSE host PID {} exceeds u32", status.pid))?;
            harness.fuse_group = Some(pid_to_native(fuse_pid, "FUSE host")?);
            harness.fuse_log_path = bytes_path(&status.log_path, "FUSE log path")?;

            wait_until(STARTUP_TIMEOUT, "default branch mount readiness", || {
                let daemon = harness
                    .daemon
                    .as_mut()
                    .ok_or_else(|| "isolated daemon was already reaped".to_string())?;
                if let Some(status) =
                    daemon.try_wait().map_err(|error| format!("poll isolated daemon: {error}"))?
                {
                    return Err(format!("isolated daemon exited while mounting: {status}"));
                }
                Ok(harness.branch_root().is_dir())
            })?;
            harness.fuse_has_sys_admin = process_has_capability(fuse_pid, CAP_SYS_ADMIN)?;
            log.append(format!(
                "mounted fuse_pid={fuse_pid} cap_sys_admin={} fuse_log={}",
                harness.fuse_has_sys_admin,
                harness.fuse_log_path.display()
            ))?;

            Ok(harness)
        }

        fn branch_root(&self) -> PathBuf {
            self.mount_path.join("branches").join(DEFAULT_BRANCH)
        }

        fn stop(&mut self, log: &mut TestLog) -> TestResult {
            self.client
                .unmount_agentharborfs_fuse(b"")
                .map_err(|error| format!("unmount isolated daemon FUSE filesystem: {error}"))?;
            wait_until(SHUTDOWN_TIMEOUT, "test-owned FUSE host exit", || {
                let Some(group) = self.fuse_group else {
                    return Ok(true);
                };
                Ok(!process_group_exists(group)?)
            })?;
            self.fuse_group = None;

            send_group_signal(self.daemon_group, libc::SIGTERM)?;
            let status = wait_for_child_exit(
                self.daemon
                    .as_mut()
                    .ok_or_else(|| "isolated daemon already reaped".to_string())?,
                SHUTDOWN_TIMEOUT,
                "isolated daemon",
            )?;
            self.daemon.take();
            if !status.success() {
                return Err(format!("isolated daemon exited unsuccessfully: {status}"));
            }
            log.append(format!("isolated daemon exited with {status}"))?;
            self.cleanly_stopped = true;
            Ok(())
        }
    }

    impl Drop for IsolatedDaemonMount {
        fn drop(&mut self) {
            if self.cleanly_stopped {
                return;
            }
            // These paths and process groups were created by this harness.
            // Never use a global daemonctl lookup, `pkill`, or a shared mount.
            let _ = self.client.unmount_agentharborfs_fuse(b"");
            if let Some(group) = self.fuse_group {
                let _ = send_group_signal(group, libc::SIGKILL);
            }
            let _ = send_group_signal(self.daemon_group, libc::SIGKILL);
            if let Some(daemon) = self.daemon.as_mut() {
                let _ = wait_for_child_exit(daemon, Duration::from_secs(2), "cleanup daemon");
            }
        }
    }

    fn workspace_binary(variable: &str) -> TestResult<PathBuf> {
        let path = std::env::var_os(variable).map(PathBuf::from).ok_or_else(|| {
            format!("{variable} is unset; run tests through the documented just target")
        })?;
        require_executable(&path, variable)?;
        Ok(path)
    }

    fn require_executable(path: &Path, label: &str) -> TestResult {
        if path.is_file() {
            Ok(())
        } else {
            Err(format!("{label} is not a file: {}", path.display()))
        }
    }

    fn path_bytes(path: &Path) -> Vec<u8> {
        path.to_string_lossy().into_owned().into_bytes()
    }

    fn bytes_path(bytes: &[u8], label: &str) -> TestResult<PathBuf> {
        String::from_utf8(bytes.to_vec())
            .map(PathBuf::from)
            .map_err(|error| format!("{label} is not UTF-8: {error}"))
    }

    fn pid_to_native(pid: u32, label: &str) -> TestResult<libc::pid_t> {
        let native = libc::pid_t::try_from(pid)
            .map_err(|_| format!("{label} PID {pid} does not fit pid_t"))?;
        if native <= 0 {
            Err(format!("{label} reported invalid PID {pid}"))
        } else {
            Ok(native)
        }
    }

    fn wait_until(
        timeout: Duration,
        description: &str,
        mut predicate: impl FnMut() -> TestResult<bool>,
    ) -> TestResult {
        let deadline = Instant::now() + timeout;
        loop {
            if predicate()? {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out after {timeout:?} waiting for {description}"
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn wait_for_child_exit(
        child: &mut Child,
        timeout: Duration,
        description: &str,
    ) -> TestResult<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) =
                child.try_wait().map_err(|error| format!("poll {description}: {error}"))?
            {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out after {timeout:?} waiting for {description} exit"
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn send_group_signal(group: libc::pid_t, signal: libc::c_int) -> TestResult {
        // SAFETY: every group passed here was created by this test immediately
        // before exec. A negative PID confines the signal to that owned group.
        if unsafe { libc::kill(-group, signal) } == 0 {
            Ok(())
        } else {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                Ok(())
            } else {
                Err(format!(
                    "signal process group {group} with {signal}: {error}"
                ))
            }
        }
    }

    fn process_group_exists(group: libc::pid_t) -> TestResult<bool> {
        // SAFETY: signal zero only probes the test-owned process group.
        if unsafe { libc::kill(-group, 0) } == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(false),
            Some(libc::EPERM) => Ok(true),
            _ => Err(format!("probe process group {group}: {error}")),
        }
    }

    fn process_has_capability(pid: u32, capability: u32) -> TestResult<bool> {
        let status_path = PathBuf::from(format!("/proc/{pid}/status"));
        let status = fs::read_to_string(&status_path)
            .map_err(|error| format!("read {}: {error}", status_path.display()))?;
        let raw = status
            .lines()
            .find_map(|line| line.strip_prefix("CapEff:\t"))
            .ok_or_else(|| format!("{} has no CapEff field", status_path.display()))?;
        let effective = u64::from_str_radix(raw.trim(), 16)
            .map_err(|error| format!("parse CapEff {raw:?}: {error}"))?;
        Ok(effective & (1_u64 << capability) != 0)
    }

    fn strip_ansi(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut output = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'[' {
                index += 2;
                while index < bytes.len() && bytes[index] != b'm' {
                    index += 1;
                }
                index = index.saturating_add(1);
            } else {
                output.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(output).unwrap_or_else(|_| input.to_string())
    }

    fn metric(line: &str, key: &str) -> TestResult<u64> {
        let needle = format!("{key}=");
        let start = line
            .find(&needle)
            .ok_or_else(|| format!("metrics line missing {key:?}: {line}"))?
            + needle.len();
        let rest = &line[start..];
        let end = rest.find(|character: char| !character.is_ascii_digit()).unwrap_or(rest.len());
        rest[..end]
            .parse()
            .map_err(|error| format!("parse {key} from metrics line: {error}; line={line}"))
    }

    fn run_stress(root: &Path, log: &mut TestLog) -> TestResult {
        let deps = root.join("subproc_deps");
        fs::create_dir_all(&deps).map_err(|error| format!("create {}: {error}", deps.display()))?;

        const PROCESSES: usize = 32;
        const ITERATIONS: usize = 50;
        let mut children = Vec::with_capacity(PROCESSES);
        for process in 0..PROCESSES {
            let script = format!(
                r#"
set -eu
deps='{deps}'
process={process}
processes={PROCESSES}
iterations={ITERATIONS}
for iteration in $(seq 0 $((iterations - 1))); do
    own="$deps/p${{process}}_i${{iteration}}.dat"
    expected="p${{process}}i${{iteration}}"
    printf '%s' "$expected" > "$own"
    got=$(cat "$own")
    if [ "$got" != "$expected" ]; then
        printf 'self-read p%d i%d: got %s want %s\n' "$process" "$iteration" "$got" "$expected" >&2
        exit 11
    fi
    if [ "$iteration" -gt 0 ]; then
        sibling_process=$(( (process + 1) % processes ))
        sibling_iteration=$(( iteration - 1 ))
        sibling="$deps/p${{sibling_process}}_i${{sibling_iteration}}.dat"
        sibling_expected="p${{sibling_process}}i${{sibling_iteration}}"
        deadline=$(( $(date +%s) + 10 ))
        while [ ! -e "$sibling" ]; do
            if [ "$(date +%s)" -ge "$deadline" ]; then
                printf 'sibling read p%d i%d: %s never appeared\n' "$process" "$iteration" "$sibling" >&2
                exit 12
            fi
        done
        sibling_got=$(cat "$sibling")
        if [ "$sibling_got" != "$sibling_expected" ]; then
            printf 'sibling read p%d i%d: %s got %s want %s\n' \
                "$process" "$iteration" "$sibling" "$sibling_got" "$sibling_expected" >&2
            exit 13
        fi
    fi
done
"#,
                deps = deps.display(),
            );
            let child = Command::new("bash")
                .arg("-c")
                .arg(script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| format!("spawn stress subprocess {process}: {error}"))?;
            children.push((process, child));
        }

        let mut failures = Vec::new();
        for (process, child) in children {
            let output = child
                .reliable_wait_with_output()
                .map_err(|error| format!("wait for stress subprocess {process}: {error}"))?;
            if !output.status.success() {
                failures.push(format!(
                    "subprocess {process} exited with {}; stderr:\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
        }
        if !failures.is_empty() {
            return Err(format!(
                "daemon-mediated stress found {} failure(s):\n{}",
                failures.len(),
                failures.join("\n---\n")
            ));
        }

        let files = fs::read_dir(&deps)
            .map_err(|error| format!("read stress output {}: {error}", deps.display()))?
            .count();
        let expected = PROCESSES * ITERATIONS;
        if files != expected {
            return Err(format!(
                "stress produced {files} files, expected exactly {expected}"
            ));
        }
        log.append(format!(
            "stress completed: processes={PROCESSES} iterations={ITERATIONS} files={files}"
        ))
    }

    fn run_case(log: &mut TestLog) -> TestResult {
        let mut mount = IsolatedDaemonMount::new(log)?;
        run_stress(&mount.branch_root(), log)?;
        let fuse_log_path = mount.fuse_log_path.clone();
        let fuse_has_sys_admin = mount.fuse_has_sys_admin;
        mount.stop(log)?;
        log.append_artifact("FUSE host log", &fuse_log_path)?;

        let raw = fs::read_to_string(&fuse_log_path)
            .map_err(|error| format!("read FUSE host log {}: {error}", fuse_log_path.display()))?;
        let text = strip_ansi(&raw);
        let metrics = text
            .lines()
            .rfind(|line| line.contains("passthrough metrics snapshot"))
            .ok_or_else(|| {
                format!(
                    "no passthrough metrics snapshot in {}",
                    fuse_log_path.display()
                )
            })?;
        let attempts = metric(metrics, "attempts")?;
        let successes = metric(metrics, "successes")?;
        let ioctl_failed = metric(metrics, "ioctl_failed")?;
        if attempts == 0 {
            return Err(format!("passthrough was never attempted: {metrics}"));
        }

        if fuse_has_sys_admin {
            if successes == 0 || ioctl_failed != 0 {
                return Err(format!(
                    "CAP_SYS_ADMIN host did not engage passthrough successfully: {metrics}"
                ));
            }
        } else {
            if successes != 0 || ioctl_failed == 0 {
                return Err(format!(
                    "unprivileged host did not exercise the expected EPERM fallback: {metrics}"
                ));
            }
            let reason = concat!(
                "FUSE passthrough ioctl verification requires host-level CAP_SYS_ADMIN; ",
                "the isolated daemon workload and explicit EPERM fallback passed"
            );
            ci_skip_tracker::record_skipped_test(
                "daemon_passthrough::privileged_fuse_backing_open",
                reason,
            );
            log.append(format!("tracked unavailable capability: {reason}"))?;
        }
        Ok(())
    }

    /// Heavy cross-process read-after-write regression through a real,
    /// isolated snapshots daemon and HostFs-backed FUSE host.
    #[test]
    fn passthrough_many_subprocesses_concurrent_create_read() {
        let mut log = TestLog::create().expect("create unique full-output test log");
        if let Err(error) = run_case(&mut log) {
            panic!("{error}; full log: {}", log.path.display());
        }
    }
}
