// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cancellation-safe launcher and output ownership. A logical stop only requests
//! retirement; the shared joined outcome is the caller's cleanup barrier.
//! Windows uses exact Job handles. Unix retains an unreaped root while signalling
//! its process group; escaped groups remain outside this qualified guarantee.
//! Unix Tokio post-spawn constructor errors still lack allocation classification;
//! that existing gap and crash-atomic Windows allocation require separate work.
//! This handle is not a whole-assignment discharge certificate.

use super::{
    AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT, AgentProcessOutcome, capture_output_tail,
    output_tail_to_string,
};
use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::{
    future::Future,
    io,
    pin::Pin,
    process::{Command, Stdio},
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::task::{AbortHandle, JoinError};
use tokio_util::sync::CancellationToken;

type JoinedOutcome = Result<AgentProcessOutcome, Arc<JoinError>>;

/// Cloneable ownership of one process lifecycle. `abort` requests cooperative
/// retirement; awaiting any clone joins the owner only after process and reader
/// cleanup. Dropping a temporary clone does not stop the process. Dropping the
/// final external handle requests stop but is NOT physical-retirement evidence.
/// A failed/cancelled caller can retry using the retained handle in its registry.
#[derive(Clone)]
pub struct AgentProcessHandle {
    result: Shared<BoxFuture<'static, JoinedOutcome>>,
    cancel: CancellationToken,
    external: Arc<ExternalOwner>,
    task: AbortHandle,
    #[cfg(test)]
    phase: Option<TestPhase>,
}

/// Test-only observation of actual owner transitions, never a cleanup trigger.
#[cfg(test)]
#[derive(Clone, Default)]
pub(super) struct TestPhase(Arc<std::sync::atomic::AtomicU8>);

#[cfg(test)]
impl TestPhase {
    fn publish(&self, phase: u8) {
        self.0.store(phase, std::sync::atomic::Ordering::Release);
    }
    pub(super) fn get(&self) -> u8 {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

struct ExternalOwner(CancellationToken);

impl Drop for ExternalOwner {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl std::fmt::Debug for AgentProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentProcessHandle")
            .field("finished", &self.is_finished())
            .finish()
    }
}

impl AgentProcessHandle {
    /// Start an owner that cooperatively retires its resources when cancelled.
    /// The owner MUST retain resources through cleanup errors and MUST NOT return
    /// an outcome until physical cleanup finishes. Panics remain join errors;
    /// callers must not infer retirement from those errors.
    pub(super) fn spawn<F, Fut>(owner: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = AgentProcessOutcome> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let task = tokio::spawn(owner(cancel.clone()));
        let abort = task.abort_handle();
        Self {
            result: async move { task.await.map_err(Arc::new) }.boxed().shared(),
            external: Arc::new(ExternalOwner(cancel.clone())),
            cancel,
            task: abort,
            #[cfg(test)]
            phase: None,
        }
    }

    /// Construct a controlled lifecycle fixture for cross-crate tests.
    ///
    /// Fixture outcomes are NOT process-absence receipts. Production callers
    /// must obtain their handle from `AgentExecutor`, which owns real cleanup.
    #[cfg(feature = "test-support")]
    pub fn spawn_test_owner<F, Fut>(owner: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = AgentProcessOutcome> + Send + 'static,
    {
        Self::spawn(owner)
    }

    /// Run a caller-supplied command through the production owner for
    /// cross-crate cancellation tests.
    ///
    /// Unlike [`Self::spawn_test_owner`] this drives [`run`], so the platform
    /// containment and its joined retirement are exercised exactly as in
    /// production. It remains a fixture: it builds no agent command line and
    /// records no session, so production callers must keep obtaining their
    /// handle from `AgentExecutor`.
    #[cfg(feature = "test-support")]
    pub fn spawn_contained_command_for_test(args: Vec<String>) -> Self {
        assert!(
            !args.is_empty(),
            "contained command fixture needs a program"
        );
        Self::spawn(move |cancel| {
            run(
                args,
                Vec::new(),
                Vec::new(),
                cancel,
                #[cfg(test)]
                TestPhase::default(),
            )
        })
    }

    #[cfg(test)]
    pub(super) fn observe_phase(mut self, phase: TestPhase) -> Self {
        self.phase = Some(phase);
        self
    }

    #[cfg(test)]
    pub(super) fn phase(&self) -> u8 {
        self.phase.as_ref().map_or(0, TestPhase::get)
    }

    /// Request stop; this never aborts the resource-owning future.
    pub fn abort(&self) {
        self.cancel.cancel();
    }

    /// Whether an explicit or final-owner stop was requested. This is intent,
    /// not retirement proof; collectors must leave terminal status to its caller.
    pub fn is_stop_requested(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Whether the resource owner has returned (join errors still require care).
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Compare registry ownership without relying on recyclable process IDs.
    pub fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.external, &other.external)
    }
}

impl Future for AgentProcessHandle {
    type Output = JoinedOutcome;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.result).poll(cx)
    }
}

/// Own both read futures structurally: no capture JoinHandle can detach on
/// cancellation. On Windows the underlying read can outlive a dropped future,
/// so the process guard also closes all contained writers if unwinding occurs.
///
/// `env_remove` names inherited variables the child must NOT see; they are
/// removed before `env` is applied, so a variable named in both is set to the
/// value `env` gives it.
pub(super) async fn run(
    args: Vec<String>,
    env: Vec<(String, String)>,
    env_remove: Vec<String>,
    cancel: CancellationToken,
    #[cfg(test)] phase: TestPhase,
) -> AgentProcessOutcome {
    if cancel.is_cancelled() {
        return AgentProcessOutcome::failure(None, "cancelled before spawn");
    }
    let mut command = Command::new(&args[0]);
    command.args(&args[1..]);
    for name in &env_remove {
        command.env_remove(name);
    }
    command.envs(env).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut process = match Process::spawn(command).await {
        Ok(process) => process,
        Err(error) => return AgentProcessOutcome::failure(None, error.to_string()),
    };
    let (stdout, stderr) = match process.take_readers() {
        Ok(readers) => readers,
        Err(error) => {
            let _ = process.retire().await;
            return AgentProcessOutcome::failure(None, error.to_string());
        }
    };
    let mut readers = std::pin::pin!(async {
        tokio::join!(capture_output_tail(stdout), capture_output_tail(stderr))
    });
    let mut tails = None;
    let mut root_error = None;
    #[cfg(test)]
    phase.publish(1); // Actual successfully allocated live-owner state.
    // Poll root status without allocating a blocking waiter that itself keeps
    // the Job alive. Continue draining both pipes while waiting for root exit.
    loop {
        match process.root_exited() {
            Ok(true) => {
                #[cfg(test)]
                phase.publish(2); // Exact root exit observed, before output drain.
                break;
            }
            Ok(false) => {}
            Err(error) => {
                root_error = Some(error.to_string());
                break;
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            output = &mut readers, if tails.is_none() => tails = Some(output),
            _ = tokio::time::sleep(Duration::from_millis(20)) => {},
        }
    }
    // Preserve late output after a normally exiting launcher, but expiry is a
    // reason to retire its writers, never a reason to discard a reader.
    if tails.is_none() && !cancel.is_cancelled() && root_error.is_none() {
        tokio::select! {
            output = &mut readers => tails = Some(output),
            _ = cancel.cancelled() => {},
            _ = tokio::time::sleep(AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT) => {
                tracing::warn!("Agent launcher exited with live output writers; retiring owned processes");
            },
        }
    }
    // Poll output concurrently with graceful/forced retirement so a final write
    // cannot deadlock a cooperative shutdown. Retry retains exact capabilities.
    let status = if tails.is_none() {
        let (status, output) = tokio::join!(process.retire(), &mut readers);
        tails = Some(output);
        status
    } else {
        process.retire().await
    };
    let (stdout, stderr) = tails.expect("both capture futures joined");
    #[cfg(test)]
    phase.publish(3);
    let outcome = match (root_error, status) {
        (Some(error), _) => AgentProcessOutcome::failure(None, error),
        (_, Ok(status)) if cancel.is_cancelled() => {
            AgentProcessOutcome::failure(status.code(), "agent process cancelled after retirement")
        }
        (_, Ok(status)) if status.success() => AgentProcessOutcome::success(status.code()),
        (_, Ok(status)) => AgentProcessOutcome::failure(
            status.code(),
            format!("agent process exited unsuccessfully: {status}"),
        ),
        (_, Err(error)) => AgentProcessOutcome::failure(None, error.to_string()),
    };
    outcome.with_output_tails(output_tail_to_string(stdout), output_tail_to_string(stderr))
}

#[cfg(windows)]
struct Process(ah_proc_contain::windows::WindowsCommandProcess);

#[cfg(windows)]
impl Process {
    async fn spawn(command: Command) -> io::Result<Self> {
        match ah_proc_contain::windows::WindowsCommandJob::spawn_session(command) {
            Ok(process) => Ok(Self(process)),
            Err(error) => {
                // Startup errors can retain an allocated suspended process.
                while let Err(cleanup) = error.retire(Duration::from_millis(100)) {
                    tracing::warn!(%cleanup, "Retrying failed agent startup retirement");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(io::Error::other(error))
            }
        }
    }
    fn take_readers(
        &mut self,
    ) -> io::Result<(tokio::process::ChildStdout, tokio::process::ChildStderr)> {
        Ok((
            tokio::process::ChildStdout::from_std(
                self.0.stdout.take().ok_or_else(|| io::Error::other("missing stdout"))?,
            )?,
            tokio::process::ChildStderr::from_std(
                self.0.stderr.take().ok_or_else(|| io::Error::other("missing stderr"))?,
            )?,
        ))
    }
    fn root_exited(&self) -> io::Result<bool> {
        self.0.try_wait().map(|status| status.is_some())
    }
    async fn retire(&mut self) -> io::Result<std::process::ExitStatus> {
        // Preserve the launcher's real status before terminating leftover children.
        let original = self.0.try_wait();
        loop {
            match self.0.control.terminate_and_wait(Duration::from_millis(100)) {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(%error, "Retrying owned agent Job retirement");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        match original {
            Ok(Some(status)) => Ok(status),
            _ => self.0.wait(),
        }
    }
}

#[cfg(unix)]
struct Process {
    child: tokio::process::Child,
    pid: u32,
    armed: bool,
}

#[cfg(unix)]
impl Process {
    async fn spawn(mut command: Command) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let child = tokio::process::Command::from(command).kill_on_drop(false).spawn()?;
        Ok(Self {
            pid: child.id().expect("newly spawned child has a PID"),
            child,
            armed: true,
        })
    }
    fn take_readers(
        &mut self,
    ) -> io::Result<(tokio::process::ChildStdout, tokio::process::ChildStderr)> {
        Ok((
            self.child.stdout.take().ok_or_else(|| io::Error::other("missing stdout"))?,
            self.child.stderr.take().ok_or_else(|| io::Error::other("missing stderr"))?,
        ))
    }
    fn root_exited(&self) -> io::Result<bool> {
        // WNOWAIT is supported by Linux and Darwin. Keep the root unreaped until
        // the final group signal, reserving its PID/PGID against identity reuse.
        // Zero si_pid first because WNOHANG may leave siginfo untouched when
        // nothing is waitable. WNOWAIT leaves the exit available for later reap:
        // https://man7.org/linux/man-pages/man2/waitpid.2.html
        // Darwin's implementation likewise guards reap with !WNOWAIT:
        // https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_exit.c
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                self.pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { info.si_pid() } != 0)
    }
    fn signal(&self, signal: i32) -> io::Result<()> {
        // ECHILD means somebody reaped away our identity reservation. Refuse
        // signalling in that state, including from the panic fallback.
        self.root_exited()?;
        // The owned root is not yet reaped, so its private PGID cannot be reused.
        if unsafe { libc::kill(-(self.pid as i32), signal) } == -1 {
            let error = io::Error::last_os_error();
            if !group_signal_found_no_live_member(error.raw_os_error()) {
                return Err(error);
            }
        }
        Ok(())
    }
    async fn retire(&mut self) -> io::Result<std::process::ExitStatus> {
        if !self.known_root_exited().await {
            if let Err(error) = self.signal(libc::SIGTERM) {
                tracing::warn!(%error, "Agent group TERM failed");
            }
            let deadline = tokio::time::Instant::now() + AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT;
            while !self.known_root_exited().await && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        loop {
            match self.signal(libc::SIGKILL) {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(%error, "Retrying owned agent group retirement");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        while !self.known_root_exited().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let status = loop {
            match self.child.wait().await {
                Ok(status) => break status,
                Err(error) => {
                    tracing::warn!(%error, "Retaining unconfirmed agent root reap");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        self.armed = false;
        Ok(status)
    }
    async fn known_root_exited(&self) -> bool {
        loop {
            match self.root_exited() {
                Ok(exited) => return exited,
                Err(error) => {
                    // In particular ECHILD is not a cleanup certificate. Keep
                    // the unresolved owner visible; no possibly recycled PGID
                    // is signalled and no workspace teardown is authorized.
                    tracing::warn!(%error, "Retaining unconfirmed agent root identity");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

/// Whether a failed `kill(-pgid, …)` only means the group has no member left to
/// signal (so retirement is complete), as opposed to a real signalling failure.
///
/// Linux reports that as `ESRCH`, and it still counts an unreaped zombie leader
/// as a member, so the call succeeds while we hold the root. Darwin's XNU does
/// not: `killpg1` (bsd/kern/kern_sig.c) skips exiting and zombie processes, and
/// when it signals nobody it returns `nfound ? 0 : (posix ? EPERM : ESRCH)`,
/// which is `EPERM` for kill(2). With the root deliberately left unreaped, a
/// group whose members have all exited therefore fails with `EPERM` on macOS,
/// and treating that as an error made `retire()` retry forever. We own the
/// group and still hold its leader, so there is no other process it could
/// name; `EPERM` there means "nobody left", exactly like `ESRCH`.
#[cfg(unix)]
fn group_signal_found_no_live_member(errno: Option<i32>) -> bool {
    // Written as a boolean rather than a `match`: with the `cfg!` folded to a
    // literal, every arm yields a bool and clippy's `match_like_matches_macro`
    // fails the `-D warnings` gate, while a `matches!` cannot carry the
    // platform condition on one arm. The two cases stay separate so the EPERM
    // rationale above still reads against the code it explains.
    errno == Some(libc::ESRCH) || (cfg!(target_vendor = "apple") && errno == Some(libc::EPERM))
}

#[cfg(unix)]
impl Drop for Process {
    fn drop(&mut self) {
        // Panic/runtime-loss fallback, not joined retirement proof. Ordinary
        // cancellation keeps the owner alive through retire() and both readers.
        if self.armed {
            let _ = self.signal(libc::SIGKILL);
            // Tokio Child retains its non-killing orphan-reaper fallback. Only
            // our checked group signal may kill: ECHILD must never fall through
            // to Tokio's PID-based kill-on-drop after the reservation is lost.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
        succeeded: bool,
    }

    impl TestLog {
        fn new(name: &str) -> anyhow::Result<Self> {
            let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/agent-process-retirement")
                .join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir_all(&log_dir)?;
            let path = log_dir.join(format!("{name}.log"));
            let mut file = std::fs::File::create(&path)?;
            writeln!(file, "phase=fixture-setup")?;
            Ok(Self {
                path,
                file,
                succeeded: false,
            })
        }
    }

    impl Drop for TestLog {
        // Test-only failure diagnostics: this path reports where the evidence
        // file lives while the harness is tearing the test thread down, so it
        // must reach the captured test stderr rather than the tracing sink.
        #[allow(clippy::disallowed_methods)]
        fn drop(&mut self) {
            if let Err(error) = self.file.flush() {
                eprintln!("Cannot flush {}: {error}", self.path.display());
            }
            if !self.succeeded || std::thread::panicking() {
                eprintln!(
                    "Process owner log: {} ({} bytes)",
                    self.path.display(),
                    self.file.metadata().map_or(0, |m| m.len())
                );
            }
        }
    }

    /// `env_remove` takes inherited variables away from the launched process
    /// (the daemon's environment is the operator's), while a variable the
    /// launch sets explicitly is still set even when it is also named.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_agent_process_env_remove_hides_inherited_variables() -> anyhow::Result<()> {
        let mut log = TestLog::new("env-remove")?;
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("env.txt");
        let script = format!(
            "printf '%s|%s|%s' \"${{HOME:-}}\" \"${{KEEP:-}}\" \"${{PATH:+path}}\" > '{}'",
            out.display()
        );
        let outcome = run(
            vec!["sh".to_string(), "-c".to_string(), script],
            vec![("KEEP".to_string(), "kept".to_string())],
            vec!["HOME".to_string(), "KEEP".to_string()],
            CancellationToken::new(),
            TestPhase::default(),
        )
        .await;
        writeln!(log.file, "outcome={outcome:?}")?;
        assert!(outcome.success, "{outcome:?}");
        let seen = std::fs::read_to_string(&out)?;
        writeln!(log.file, "seen={seen}")?;
        assert_eq!(seen, "|kept|path");
        log.succeeded = true;
        Ok(())
    }

    #[tokio::test]
    async fn test_agent_process_concurrent_final_handle_drops_request_stop() -> anyhow::Result<()> {
        let mut log = TestLog::new("concurrent-drops")?;
        for iteration in 0..32 {
            writeln!(log.file, "iteration={iteration} phase=start")?;
            let (stopped, observed) = tokio::sync::oneshot::channel();
            let handle = AgentProcessHandle::spawn(|cancel| async move {
                cancel.cancelled().await;
                let _ = stopped.send(());
                AgentProcessOutcome::success(None)
            });
            let completion = handle.result.clone();
            let second = handle.clone();
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let other = barrier.clone();
            std::thread::scope(|scope| {
                scope.spawn(move || {
                    barrier.wait();
                    drop(handle);
                });
                scope.spawn(move || {
                    other.wait();
                    drop(second);
                });
            });
            tokio::time::timeout(Duration::from_secs(2), observed).await??;
            assert!(completion.await?.success);
            writeln!(log.file, "iteration={iteration} phase=joined")?;
        }
        writeln!(
            log.file,
            "32 concurrent final drops requested stop and joined"
        )?;
        log.succeeded = true;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_agent_process_lost_root_reservation_refuses_signalling_and_retirement()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("lost-root")?;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 0"]);
        let mut process = Process::spawn(cmd).await?;
        writeln!(log.file, "owned_root={}", process.pid)?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while !process.root_exited()? {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Ok::<_, io::Error>(())
        })
        .await??;
        // Reap externally, deliberately leaving Tokio's Child unaware. This is
        // the stale-internal-PID state that kill_on_drop(true) would mishandle.
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(process.pid as i32, &mut status, libc::WNOHANG) },
            process.pid as i32
        );
        assert_eq!(
            process.signal(libc::SIGKILL).unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(tokio::time::timeout(Duration::from_millis(25), process.retire()).await.is_err());
        drop(process); // Must use non-killing Tokio orphan cleanup, not stale PID kill.
        writeln!(
            log.file,
            "ECHILD refused group signal; retirement remained pending"
        )?;
        log.succeeded = true;
        Ok(())
    }
}
