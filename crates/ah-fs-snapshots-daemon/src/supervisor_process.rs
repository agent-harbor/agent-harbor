// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lifecycle helpers for test- and daemon-owned AgentHarborFS transport processes.
//!
//! The FUSE and interpose supervisors have the same ownership contract: each
//! transport starts in a fresh process group, receives a grace period after
//! `SIGTERM`, and is then killed and reaped within a second bounded interval.
//! Keeping that contract here prevents either supervisor from accidentally
//! reintroducing an unbounded `Child::wait` during daemon shutdown.

use std::io;
use std::os::unix::process::CommandExt;

use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant, sleep, timeout};

/// Production time bounds for stopping an AgentHarborFS transport.
pub(crate) const TRANSPORT_TERMINATION_POLICY: TerminationPolicy = TerminationPolicy::new(
    Duration::from_secs(5),
    Duration::from_secs(1),
    Duration::from_millis(50),
);

/// Time bounds used by [`terminate_and_reap`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct TerminationPolicy {
    term_grace: Duration,
    kill_reap: Duration,
    poll_interval: Duration,
}

impl TerminationPolicy {
    pub(crate) const fn new(
        term_grace: Duration,
        kill_reap: Duration,
        poll_interval: Duration,
    ) -> Self {
        Self {
            term_grace,
            kill_reap,
            poll_interval,
        }
    }
}

/// Make a transport process an explicitly owned process tree.
///
/// A distinct process group lets shutdown reach helper processes spawned by a
/// shell wrapper as well as the direct child. `kill_on_drop` is a final safety
/// net if the supervisor future itself is aborted after bounded cleanup fails.
pub(crate) fn configure_owned_process(command: &mut Command) {
    command.kill_on_drop(true);
    command.as_std_mut().process_group(0);
}

/// Capabilities a transport keeps once it no longer runs as root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetainedCapabilities {
    /// None: the transport is an ordinary process of the requesting user.
    /// The interpose daemon runs this way; its branch view is then mounted
    /// through `fusermount3`, which checks the mount point itself.
    Nothing,
    /// `CAP_SYS_ADMIN` alone, raised to the ambient set so it survives
    /// `execve`. The FUSE host keeps it for `FUSE_DEV_IOC_BACKING_OPEN`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SysAdmin,
}

/// Whether a transport spawned for `uid` must leave the supervisor's root
/// identity: when the supervisor runs as root and the requester does not.
///
/// A transport that kept root acted on paths its requester controls with
/// root's authority: the interpose daemon chowned a snapshot export's
/// symlinked entries to the requester (audit-mgr #361;
/// `specs/Sandboxing/Privileged-Daemon.md` § "Identity").
pub(crate) fn drops_privileges(supervisor_euid: u32, uid: u32) -> bool {
    supervisor_euid == 0 && uid != 0
}

/// Arrange for `command` to run as `uid:gid`, with the requester's
/// supplementary groups and only the capabilities `retained` names.
///
/// Call it only when [`drops_privileges`] says so: a non-root supervisor
/// cannot change its groups (`setgroups` needs `CAP_SETGID`).
///
/// The child sets its groups, then its gid, then its uid (`setgid` after
/// `setuid` would fail). With [`RetainedCapabilities::Nothing`] it then
/// checks that it cannot become root again, so a failed drop never reaches
/// `execve` (CERT POS37-C).
#[cfg(unix)]
pub(crate) fn drop_privileges_before_exec(
    command: &mut Command,
    uid: u32,
    gid: u32,
    retained: RetainedCapabilities,
) {
    let username = lookup_username(uid);
    // SAFETY: the closure runs in the forked child before `execve`. It calls
    // only the identity and capability system calls below plus
    // `initgroups`, which the FUSE host spawn has used here since it first
    // dropped privileges.
    unsafe {
        command.pre_exec(move || {
            #[cfg(target_os = "linux")]
            if retained == RetainedCapabilities::SysAdmin
                && libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) != 0
            {
                // PR_SET_KEEPCAPS keeps the permitted set across setuid;
                // without it a 0 → non-zero setuid clears every capability.
                return Err(io::Error::last_os_error());
            }
            let groups_set = match &username {
                Some(name) => libc::initgroups(name.as_ptr(), gid as _) == 0,
                None => false,
            };
            if !groups_set && libc::setgroups(0, std::ptr::null()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::setgid(gid) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::setuid(uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            match retained {
                RetainedCapabilities::Nothing => {
                    if libc::setuid(0) == 0 || libc::geteuid() == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "the transport could become root again after dropping privileges",
                        ));
                    }
                }
                RetainedCapabilities::SysAdmin => {
                    #[cfg(target_os = "linux")]
                    raise_ambient_sys_admin()?;
                }
            }
            Ok(())
        });
    }
}

/// Keep `CAP_SYS_ADMIN` alone, in the ambient set, across `execve`.
///
/// After a 0 → non-zero setuid the kernel marks the process non-dumpable,
/// and a non-dumpable process loses its ambient set on `execve`, so dumpable
/// is restored first. Linux capability v3: 64 bits in two 32-bit words;
/// `CAP_SYS_ADMIN` (21) is in the low one (capabilities(7)).
#[cfg(target_os = "linux")]
unsafe fn raise_ambient_sys_admin() -> io::Result<()> {
    const CAP_SYS_ADMIN: u32 = 21;
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    #[repr(C)]
    struct CapUserHeader {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    struct CapUserData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    // SAFETY: plain system calls on this process with valid arguments.
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) != 0 {
            return Err(io::Error::last_os_error());
        }
        let header = CapUserHeader {
            version: LINUX_CAPABILITY_VERSION_3,
            pid: 0,
        };
        let bit = 1u32 << CAP_SYS_ADMIN;
        let data = [
            CapUserData {
                effective: bit,
                permitted: bit,
                inheritable: bit,
            },
            CapUserData {
                effective: 0,
                permitted: 0,
                inheritable: 0,
            },
        ];
        if libc::syscall(
            libc::SYS_capset,
            &header as *const CapUserHeader,
            data.as_ptr(),
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        if libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_RAISE,
            CAP_SYS_ADMIN as libc::c_ulong,
            0,
            0,
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The user name of `uid` from the password database, for `initgroups`.
/// `None` when the user is unknown or the lookup fails.
#[cfg(unix)]
pub(crate) fn lookup_username(uid: u32) -> Option<std::ffi::CString> {
    use std::ffi::CStr;
    // getpwuid_r(3) with a buffer larger than _SC_GETPW_R_SIZE_MAX usually is.
    let mut buf = vec![0u8; 4096];
    // SAFETY: `passwd` is plain data; getpwuid_r fills it or leaves `result`
    // null, and its strings point into `buf`, which outlives their use here.
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let ret = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };
    if ret != 0 || result.is_null() {
        return None;
    }
    let name_ptr = unsafe { (*result).pw_name };
    if name_ptr.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(name_ptr) }.to_owned())
}

/// Retains the process-group identity after Tokio has reaped the direct child.
///
/// `tokio::process::Child::id` becomes `None` after a successful wait, but a
/// transport helper may still be alive in the group. Keeping the pgid in this
/// guard lets every cleanup retry address the same tree. The non-blocking drop
/// fallback is intentionally only a safety net for runtime/task teardown; the
/// normal path confirms group absence and disarms it.
pub(crate) struct ProcessGroupGuard {
    process_group: libc::pid_t,
    armed: bool,
}

impl ProcessGroupGuard {
    pub(crate) fn for_child(child: &Child) -> io::Result<Self> {
        let child_pid = child.id().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "transport child has no PID after spawn",
            )
        })?;
        let process_group = i32::try_from(child_pid).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("transport PID {child_pid} does not fit in pid_t"),
            )
        })?;
        Ok(Self {
            process_group,
            armed: true,
        })
    }

    pub(crate) fn id(&self) -> libc::pid_t {
        self.process_group
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: this is the cached process-group identifier of a child
            // placed in its own group before spawn. Drop never waits.
            let result = unsafe { libc::kill(-self.process_group, libc::SIGKILL) };
            if result != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    tracing::warn!(
                        process_group = self.process_group,
                        error = %error,
                        "failed to send fallback SIGKILL to transport process group"
                    );
                }
            }
        }
    }
}

/// Stop an owned transport process and reap its direct child without an
/// unbounded wait.
///
/// Negative PIDs address a Unix process group; see `kill(2)`:
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/kill.html>.
pub(crate) async fn terminate_and_reap(
    child: &mut Child,
    process_group: &mut ProcessGroupGuard,
    policy: TerminationPolicy,
) -> io::Result<()> {
    if process_tree_is_gone(child, process_group)? {
        return Ok(());
    }

    signal_process_group(process_group.id(), libc::SIGTERM)?;
    if wait_for_process_tree_exit(
        child,
        process_group,
        policy.term_grace,
        policy.poll_interval,
    )
    .await?
    {
        return Ok(());
    }

    signal_process_group(process_group.id(), libc::SIGKILL)?;
    if wait_for_process_tree_exit(child, process_group, policy.kill_reap, policy.poll_interval)
        .await?
    {
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "transport process group {} was not reaped within {:?} after SIGKILL",
            process_group.id(),
            policy.kill_reap
        ),
    ))
}

async fn wait_for_process_tree_exit(
    child: &mut Child,
    process_group: &mut ProcessGroupGuard,
    wait_limit: Duration,
    poll_interval: Duration,
) -> io::Result<bool> {
    let deadline = Instant::now() + wait_limit;
    loop {
        if process_tree_is_gone(child, process_group)? {
            return Ok(true);
        }

        let now = Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        sleep(poll_interval.min(deadline.saturating_duration_since(now))).await;
    }
}

fn process_tree_is_gone(
    child: &mut Child,
    process_group: &mut ProcessGroupGuard,
) -> io::Result<bool> {
    let child_reaped = child.try_wait()?.is_some();
    let group_gone = !process_group_exists(process_group.id())?;
    if child_reaped && group_gone {
        process_group.disarm();
        Ok(true)
    } else {
        Ok(false)
    }
}

fn process_group_exists(process_group: libc::pid_t) -> io::Result<bool> {
    // SAFETY: signal zero probes existence and does not deliver a signal.
    let result = unsafe { libc::kill(-process_group, 0) };
    if result == 0 {
        return Ok(true);
    }

    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        // A group that exists but belongs to another identity is still live.
        Some(libc::EPERM) => Ok(true),
        _ => Err(error),
    }
}

fn signal_process_group(process_group: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    // SAFETY: `kill` only observes the integer process-group identifier and
    // signal number. The child was placed in this group before `spawn` returned.
    let result = unsafe { libc::kill(-process_group, signal) };
    if result == 0 {
        return Ok(());
    }

    let error = io::Error::last_os_error();
    // The process may exit between the preceding poll and this signal. In that
    // race there is nothing left to terminate, so the subsequent reap poll is
    // the authoritative result.
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

/// Cancellation-safe ownership for a transport supervisor task.
///
/// A waiter only ever borrows the `JoinHandle` in place. Timing out or
/// cancelling that waiter therefore leaves the same task owned and available
/// to a later cleanup request instead of detaching the only child owner.
pub(crate) struct OwnedSupervisor {
    state: Mutex<SupervisorState>,
}

enum SupervisorState {
    Running(JoinHandle<()>),
    Finished(Result<(), String>),
}

impl OwnedSupervisor {
    pub(crate) fn new(handle: JoinHandle<()>) -> Self {
        Self {
            state: Mutex::new(SupervisorState::Running(handle)),
        }
    }

    pub(crate) async fn wait(&self, wait_limit: Duration, label: &str) -> Result<(), String> {
        let mut state = self.state.lock().await;
        match &mut *state {
            SupervisorState::Finished(result) => result.clone(),
            SupervisorState::Running(handle) => match timeout(wait_limit, &mut *handle).await {
                Ok(Ok(())) => {
                    *state = SupervisorState::Finished(Ok(()));
                    Ok(())
                }
                Ok(Err(join_error)) => {
                    let error = format!("{label} supervisor task failed: {join_error}");
                    *state = SupervisorState::Finished(Err(error.clone()));
                    Err(error)
                }
                Err(_) => Err(format!(
                    "{label} supervisor did not finish cleanup within {wait_limit:?}"
                )),
            },
        }
    }

    #[cfg(test)]
    async fn is_running(&self) -> bool {
        matches!(&*self.state.lock().await, SupervisorState::Running(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::Notify;

    fn unique_test_log(test_name: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("daemon crate must be nested below the workspace root");
        let log_dir = workspace.join("target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&log_dir).expect("create supervisor process test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX epoch")
            .as_nanos();
        log_dir.join(format!("{test_name}-{}-{nanos}.log", std::process::id()))
    }

    #[tokio::test]
    async fn terminate_and_reap_kills_term_ignoring_transport_within_policy() {
        let log_path =
            unique_test_log("terminate-and-reap-kills-term-ignoring-transport-within-policy");
        let temp_dir = tempfile::tempdir().expect("create transport process temp directory");
        let ready_path = temp_dir.path().join("ready");

        // `exec` keeps the shell's ignored SIGTERM disposition while replacing
        // it with one long-lived process, so the regression has no grandchildren
        // that could escape if an assertion fails.
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("trap '' TERM; printf ready > \"$1\"; exec sleep 3600")
            .arg("agentharborfs-test-transport")
            .arg(&ready_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_owned_process(&mut command);
        let mut child = command.spawn().expect("spawn TERM-ignoring transport");
        let mut process_group =
            ProcessGroupGuard::for_child(&child).expect("capture transport process group");
        let child_pid = child.id().expect("transport child PID") as libc::pid_t;

        let ready_deadline = Instant::now() + Duration::from_secs(2);
        while !ready_path.exists() && Instant::now() < ready_deadline {
            sleep(Duration::from_millis(10)).await;
        }

        let policy = TerminationPolicy::new(
            Duration::from_millis(100),
            Duration::from_secs(1),
            Duration::from_millis(10),
        );
        let started = Instant::now();
        let termination = terminate_and_reap(&mut child, &mut process_group, policy).await;
        let elapsed = started.elapsed();
        // SAFETY: signal zero does not deliver a signal; it only probes whether
        // this same-user test process still exists.
        let child_probe = unsafe { libc::kill(child_pid, 0) };
        let child_probe_error = io::Error::last_os_error();
        let diagnostics = format!(
            "ready={}\nelapsed={elapsed:?}\ntermination={termination:?}\n\
             child_pid={child_pid}\nchild_probe={child_probe}\nchild_probe_error={child_probe_error}\n",
            ready_path.exists()
        );
        std::fs::write(&log_path, diagnostics).expect("write supervisor process diagnostics");
        let log_size =
            std::fs::metadata(&log_path).expect("stat supervisor process test log").len();
        let failure_context = format!("log={} size={log_size} bytes", log_path.display());

        assert!(
            ready_path.exists(),
            "transport never became ready; {failure_context}"
        );
        assert!(
            termination.is_ok(),
            "termination failed: {termination:?}; {failure_context}"
        );
        assert!(
            elapsed >= policy.term_grace,
            "TERM-ignoring transport exited before its grace period; {failure_context}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "transport cleanup exceeded its bounded policy: {elapsed:?}; {failure_context}"
        );
        assert_eq!(
            child_probe, -1,
            "transport PID is still live; {failure_context}"
        );
        assert_eq!(
            child_probe_error.raw_os_error(),
            Some(libc::ESRCH),
            "transport PID was not reaped; {failure_context}"
        );
    }

    #[tokio::test]
    async fn terminate_and_reap_kills_group_after_leader_was_reaped() {
        let log_path = unique_test_log("terminate-and-reap-kills-group-after-leader-was-reaped");
        let temp_dir = tempfile::tempdir().expect("create descendant process temp directory");
        let descendant_path = temp_dir.path().join("descendant.pid");

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("trap '' TERM INT HUP; sleep 3600 & printf '%s\\n' \"$!\" > \"$1\"")
            .arg("agentharborfs-test-leader")
            .arg(&descendant_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_owned_process(&mut command);
        let mut child = command.spawn().expect("spawn transport leader");
        let mut process_group =
            ProcessGroupGuard::for_child(&child).expect("capture transport process group");
        let pgid = process_group.id();

        let ready_deadline = Instant::now() + Duration::from_secs(2);
        while !descendant_path.exists() && Instant::now() < ready_deadline {
            sleep(Duration::from_millis(10)).await;
        }
        let leader_status = child.wait().await.expect("reap exited transport leader");
        let descendant_pid: libc::pid_t = std::fs::read_to_string(&descendant_path)
            .expect("read descendant pid")
            .trim()
            .parse()
            .expect("parse descendant pid");

        let policy = TerminationPolicy::new(
            Duration::from_millis(100),
            Duration::from_secs(1),
            Duration::from_millis(10),
        );
        let termination = terminate_and_reap(&mut child, &mut process_group, policy).await;
        // SAFETY: signal zero only probes process and group existence.
        let descendant_probe = unsafe { libc::kill(descendant_pid, 0) };
        let descendant_error = io::Error::last_os_error();
        // SAFETY: negative pgid plus signal zero probes the whole group.
        let group_probe = unsafe { libc::kill(-pgid, 0) };
        let group_error = io::Error::last_os_error();
        let diagnostics = format!(
            "leader_status={leader_status}\npgid={pgid}\ndescendant_pid={descendant_pid}\n\
             termination={termination:?}\ndescendant_probe={descendant_probe}\n\
             descendant_error={descendant_error}\ngroup_probe={group_probe}\n\
             group_error={group_error}\n"
        );
        std::fs::write(&log_path, diagnostics).expect("write descendant cleanup diagnostics");
        let log_size =
            std::fs::metadata(&log_path).expect("stat descendant cleanup diagnostics").len();
        let failure_context = format!("log={} size={log_size} bytes", log_path.display());

        assert!(
            termination.is_ok(),
            "descendant cleanup failed: {termination:?}; {failure_context}"
        );
        assert_eq!(
            descendant_probe, -1,
            "TERM-ignoring descendant survived cleanup; {failure_context}"
        );
        assert_eq!(
            descendant_error.raw_os_error(),
            Some(libc::ESRCH),
            "descendant was not removed; {failure_context}"
        );
        assert_eq!(
            group_probe, -1,
            "transport process group survived cleanup; {failure_context}"
        );
        assert_eq!(
            group_error.raw_os_error(),
            Some(libc::ESRCH),
            "transport process group was not removed; {failure_context}"
        );
    }

    #[tokio::test]
    async fn supervisor_handle_survives_waiter_cancellation_and_timeout() {
        let log_path =
            unique_test_log("supervisor-handle-survives-waiter-cancellation-and-timeout");
        let release = Arc::new(Notify::new());
        let task_release = release.clone();
        let supervisor = Arc::new(OwnedSupervisor::new(tokio::spawn(async move {
            task_release.notified().await;
        })));

        let cancelled_supervisor = supervisor.clone();
        let cancelled_waiter = tokio::spawn(async move {
            cancelled_supervisor.wait(Duration::from_secs(30), "test").await
        });
        sleep(Duration::from_millis(20)).await;
        cancelled_waiter.abort();
        let cancelled_join = cancelled_waiter.await;
        let timed_out = supervisor.wait(Duration::from_millis(20), "test").await;
        let running_after_timeout = supervisor.is_running().await;
        release.notify_one();
        let final_wait = supervisor.wait(Duration::from_secs(1), "test").await;
        let cached_wait = supervisor.wait(Duration::from_secs(1), "test").await;

        let diagnostics = format!(
            "cancelled_join={cancelled_join:?}\ntimed_out={timed_out:?}\n\
             running_after_timeout={running_after_timeout}\nfinal_wait={final_wait:?}\n\
             cached_wait={cached_wait:?}\n"
        );
        std::fs::write(&log_path, diagnostics).expect("write supervisor ownership diagnostics");
        let log_size = std::fs::metadata(&log_path)
            .expect("stat supervisor ownership diagnostics")
            .len();
        let failure_context = format!("log={} size={log_size} bytes", log_path.display());

        assert!(
            cancelled_join.is_err_and(|error| error.is_cancelled()),
            "first waiter was not cancelled; {failure_context}"
        );
        assert!(
            timed_out.as_ref().is_err_and(|error| error.contains("did not finish cleanup")),
            "second waiter did not time out: {timed_out:?}; {failure_context}"
        );
        assert!(
            running_after_timeout,
            "timeout discarded supervisor ownership; {failure_context}"
        );
        assert!(
            final_wait.is_ok() && cached_wait.is_ok(),
            "retained supervisor could not be joined: final={final_wait:?} cached={cached_wait:?}; \
             {failure_context}"
        );
    }
}
