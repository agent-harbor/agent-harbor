// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running a short-lived probe command (`<binary> --version`) with a hard time
//! limit.
//!
//! [`std::process::Command::output`] waits for as long as the child takes. A
//! probe of an installed tool is a hint, and a tool that never answers it (a
//! wrapper waiting on a lock, an updater prompt, a hung Node shim) must not
//! hang the caller with it. [`output_within`] collects the same
//! [`Output`](std::process::Output) but gives up at a deadline:
//!
//! - On Unix the probe runs as the leader of a process group of its own, so a
//!   timeout kills the whole group with `SIGKILL` — the npm or shell shim *and*
//!   the payload it started, which otherwise would keep running and keep the
//!   output pipes open. A member that left the group (`setsid`) is not
//!   reached; that is the limit of a process-group boundary.
//! - On other platforms the direct child is killed.
//!
//! The deadline covers both the exit and the end of output: a shim that exits
//! while a grandchild keeps its stdout open is timed out too.
//!
//! # Identity
//!
//! The group is signalled only while its leader is this process's own child
//! that has not been reaped: the pipes are drained before the child is waited
//! for, and a `try_wait` that reports it still running reaps nothing. Until it
//! is reaped its PID — the group's ID — cannot be recycled, so the signal
//! cannot reach an unrelated group.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How often the leader's exit is polled once its output has ended.
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Why [`output_within`] returned no output.
#[derive(Debug, thiserror::Error)]
pub enum BoundedOutputError {
    /// The command could not be started.
    #[error("failed to start the command: {0}")]
    Spawn(#[source] std::io::Error),

    /// The command did not exit (and close its output) within the limit; it,
    /// and on Unix its process group, was killed and reaped.
    #[error("the command did not finish within {}s and was killed", .0.as_secs_f64())]
    TimedOut(Duration),

    /// Waiting for the command's exit failed.
    #[error("failed to wait for the command: {0}")]
    Wait(#[source] std::io::Error),
    /// The command wrote more than [`BoundedRun::max_output`] bytes to its
    /// stdout or stderr; it, and on Unix its process group, was ended as at
    /// its time limit and reaped.
    #[error("the command printed more than {0} bytes and was ended")]
    OutputTooLarge(usize),
}

/// How long a `<tool> --version` (or similar) probe may take. A native build
/// answers in milliseconds and an npm or other script shim in a second or two
/// on a cold cache; past this the probe is abandoned and killed.
pub const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// A failed probe, naming the command line that was probed.
///
/// Its message reads, e.g., "`tmux -V` did not answer within 15s and was
/// killed" — a user can tell which installed tool hangs.
#[derive(Debug, thiserror::Error)]
#[error("{}", describe_failure(.probe, .source))]
pub struct ProbeError {
    /// The probed command line (`program arg…`), as shown in the message.
    pub probe: String,
    /// Why the probe failed.
    #[source]
    pub source: BoundedOutputError,
}

impl ProbeError {
    /// The probed program does not exist (or is not on `PATH`).
    pub fn is_not_found(&self) -> bool {
        matches!(&self.source, BoundedOutputError::Spawn(error) if error.kind() == std::io::ErrorKind::NotFound)
    }

    /// The probe did not finish within its limit and was killed.
    pub fn is_timeout(&self) -> bool {
        matches!(self.source, BoundedOutputError::TimedOut(_))
    }
}

fn describe_failure(probe: &str, source: &BoundedOutputError) -> String {
    match source {
        BoundedOutputError::Spawn(error) => format!("`{probe}` could not be started: {error}"),
        BoundedOutputError::TimedOut(limit) => format!(
            "`{probe}` did not answer within {}s and was killed",
            limit.as_secs_f64()
        ),
        BoundedOutputError::Wait(error) => format!("waiting for `{probe}` failed: {error}"),
        BoundedOutputError::OutputTooLarge(limit) => {
            format!("`{probe}` printed more than {limit} bytes and was ended")
        }
    }
}

/// `program arg…` of a command, for [`ProbeError::probe`].
fn render_command_line(program: &std::ffi::OsStr, args: std::process::CommandArgs<'_>) -> String {
    let mut line = program.to_string_lossy().into_owned();
    for arg in args {
        line.push(' ');
        line.push_str(&arg.to_string_lossy());
    }
    line
}

/// [`output_within`] for a probe of an installed tool: a failure is a
/// [`ProbeError`] naming the command line.
pub fn probe_output(command: Command, timeout: Duration) -> Result<Output, ProbeError> {
    let probe = render_command_line(command.get_program(), command.get_args());
    output_within(command, timeout).map_err(|source| ProbeError { probe, source })
}

/// Run `command` with stdin from `/dev/null` and stdout/stderr captured, and
/// return its [`Output`] if it exits and closes both streams within `timeout`.
///
/// Past `timeout` the command (and on Unix its process group) is killed with
/// `SIGKILL`, the direct child reaped, and [`BoundedOutputError::TimedOut`]
/// returned. The call returns within `timeout` plus the time the kill and the
/// reap take.
///
/// `command`'s stdio and, on Unix, process group are overridden.
pub fn output_within(command: Command, timeout: Duration) -> Result<Output, BoundedOutputError> {
    run_bounded(
        command,
        timeout,
        Isolation::OwnGroup,
        Priority::Inherited,
        &Extras::default(),
    )
}

/// [`output_within`] for a command that must not reach a terminal: on Unix
/// the command starts a **new session** (`setsid(2)`) instead of only a new
/// process group, so it has no controlling terminal and opening `/dev/tty`
/// fails (`ENXIO`) rather than reading the user's keyboard; on Windows it
/// starts with `CREATE_NO_WINDOW | DETACHED_PROCESS`, so it neither inherits
/// nor opens a console (<https://learn.microsoft.com/windows/win32/procthread/process-creation-flags>).
/// Its stdin is `/dev/null`, as for [`output_within`].
///
/// The session leader is also the leader of a process group with its own PID
/// as the ID, so a timeout kills the group exactly as [`output_within`] does.
/// A background job that runs credential-bearing tools (the repository state
/// fetcher's Git, `specs/Repository-State-Fetcher.md` § "Credentials") uses
/// it so that no prompt can wait on a terminal.
pub fn output_within_detached(
    command: Command,
    timeout: Duration,
) -> Result<Output, BoundedOutputError> {
    run_bounded(
        command,
        timeout,
        Isolation::NewSession,
        Priority::Inherited,
        &Extras::default(),
    )
}

/// [`output_within_detached`] at reduced CPU and I/O priority, for background
/// work that must not compete with the user's own (the repository state
/// fetcher's rounds, `specs/Repository-State-Fetcher.md` § "Scheduling,
/// limits, failure and offline", "Priority"):
///
/// * Linux: the niceness is raised by 10 (`nice(2)`) and the I/O scheduling
///   class is set to idle (`ioprio_set(2)` with `IOPRIO_CLASS_IDLE`;
///   <https://man7.org/linux/man-pages/man2/ioprio_set.2.html>);
/// * macOS: the process is put in the background band
///   (`setpriority(PRIO_DARWIN_PROCESS, 0, PRIO_DARWIN_BG)`, what
///   `taskpolicy -b` does), which lowers CPU, I/O and network priority;
/// * other Unix: the niceness is raised by 10;
/// * Windows: `BELOW_NORMAL_PRIORITY_CLASS`
///   (<https://learn.microsoft.com/windows/win32/procthread/scheduling-priorities>).
///
/// Lowering a priority is best effort: a platform that refuses it still runs
/// the command, at the priority it would otherwise have had.
pub fn output_within_detached_at_low_priority(
    command: Command,
    timeout: Duration,
) -> Result<Output, BoundedOutputError> {
    run_bounded(
        command,
        timeout,
        Isolation::NewSession,
        Priority::Low,
        &Extras::default(),
    )
}

/// How [`output_with`] runs a bounded command: the choices of
/// [`output_within`], [`output_within_detached`] and
/// [`output_within_detached_at_low_priority`] together, plus two of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoundedRun {
    /// A session of its own, no controlling terminal
    /// ([`output_within_detached`]); otherwise a process group of its own.
    pub detached: bool,
    /// Reduced CPU and I/O priority
    /// ([`output_within_detached_at_low_priority`]).
    pub low_priority: bool,
    /// Bytes written to the command's stdin, which is then closed; `None`
    /// gives it `/dev/null`. The write runs on a helper thread, so a command
    /// that reads nothing cannot block the caller (the write fails once the
    /// command is gone).
    pub input: Option<Vec<u8>>,
    /// At the time limit, end the command with `SIGTERM` (to its whole
    /// process group on Linux and macOS) and allow it this long to exit
    /// before the `SIGKILL`; `None` kills at once. A program that holds lock
    /// files (Git: `packed-refs.lock`, a ref's `.lock`) removes them on
    /// `SIGTERM` (<https://git-scm.com/docs/api-lockfile>, Git's
    /// `tempfile` cleanup runs on fatal signals), and a `SIGKILL` leaves
    /// them behind. Windows has no `SIGTERM`: the command is killed at once.
    pub termination_grace: Option<Duration>,
    /// The most bytes the command may write to its stdout, and the most to
    /// its stderr; past either it is ended as at its time limit and the run
    /// answers [`BoundedOutputError::OutputTooLarge`], so a command whose
    /// output is held in memory cannot exhaust it. `None` sets no limit.
    pub max_output: Option<usize>,
}

/// Run `command` as `run` says (each field of [`BoundedRun`]), with stdout
/// and stderr captured, and return its [`Output`] if it exits and closes
/// both streams within `timeout`; past it, end it as [`output_within`] does
/// (gracefully first when `run.termination_grace` is set) and return
/// [`BoundedOutputError::TimedOut`].
pub fn output_with(
    command: Command,
    timeout: Duration,
    run: &BoundedRun,
) -> Result<Output, BoundedOutputError> {
    let isolation = if run.detached {
        Isolation::NewSession
    } else {
        Isolation::OwnGroup
    };
    let priority = if run.low_priority {
        Priority::Low
    } else {
        Priority::Inherited
    };
    let extras = Extras {
        input: run.input.clone(),
        termination_grace: run.termination_grace,
        max_output: run.max_output,
    };
    run_bounded(command, timeout, isolation, priority, &extras)
}

/// What [`BoundedRun`] adds to a bounded command beyond its isolation and
/// priority.
#[derive(Debug, Clone, Default)]
struct Extras {
    input: Option<Vec<u8>>,
    termination_grace: Option<Duration>,
    max_output: Option<usize>,
}

/// The scheduling priority of a bounded command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Priority {
    /// The parent's.
    Inherited,
    /// Reduced CPU and I/O priority ([`output_within_detached_at_low_priority`]).
    Low,
}

/// Lower the calling process's CPU and I/O priority. Runs in the forked child
/// before `exec`, so it calls only system calls (async-signal-safe), and
/// ignores their failure: a priority that cannot be lowered is kept.
#[cfg(unix)]
fn lower_own_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: a plain system call on the calling process.
    unsafe {
        libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG);
    }
    #[cfg(not(target_os = "macos"))]
    // SAFETY: `nice(2)` adjusts the calling process only.
    unsafe {
        libc::nice(10);
    }
    #[cfg(target_os = "linux")]
    {
        /// `IOPRIO_WHO_PROCESS` (`linux/ioprio.h`).
        const IOPRIO_WHO_PROCESS: libc::c_long = 1;
        /// `IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT` (`linux/ioprio.h`).
        const IOPRIO_IDLE: libc::c_long = 3 << 13;
        // SAFETY: `ioprio_set(IOPRIO_WHO_PROCESS, 0, …)` changes the calling
        // process's I/O priority only.
        unsafe {
            libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, IOPRIO_IDLE);
        }
    }
}

/// How a bounded command is separated from its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Isolation {
    /// A process group of its own (same session, same terminal).
    OwnGroup,
    /// A session of its own: no controlling terminal.
    NewSession,
}

fn run_bounded(
    mut command: Command,
    timeout: Duration,
    isolation: Isolation,
    priority: Priority,
    extras: &Extras,
) -> Result<Output, BoundedOutputError> {
    let stdin = if extras.input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    command.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
    let grace = extras.termination_grace;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        if priority == Priority::Low {
            // SAFETY: the closure runs in the forked child before exec and
            // makes only system calls (`lower_own_priority`).
            unsafe {
                command.pre_exec(|| {
                    lower_own_priority();
                    Ok(())
                });
            }
        }
        match isolation {
            Isolation::OwnGroup => {
                command.process_group(0);
            }
            Isolation::NewSession => {
                // SAFETY: the closure runs in the forked child before exec and
                // calls only `setsid`, which is async-signal-safe
                // (<https://man7.org/linux/man-pages/man7/signal-safety.7.html>).
                // The child is a fresh fork, never a group leader, so `setsid`
                // succeeds; its failure is reported as a spawn error.
                unsafe {
                    command.pre_exec(|| {
                        if libc::setsid() == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let mut flags = 0;
        if isolation == Isolation::NewSession {
            flags |= DETACHED_PROCESS | CREATE_NO_WINDOW;
        }
        if priority == Priority::Low {
            flags |= BELOW_NORMAL_PRIORITY_CLASS;
        }
        if flags != 0 {
            command.creation_flags(flags);
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (isolation, priority);
    let deadline = Instant::now() + timeout;
    let mut child = command.spawn().map_err(BoundedOutputError::Spawn)?;

    // Feed stdin on a thread of its own and close it, so the command sees
    // the end of its input. A command that never reads blocks only this
    // thread, which ends once the command is gone (the write then fails).
    if let (Some(input), Some(mut stdin)) = (extras.input.clone(), child.stdin.take()) {
        let spawned = std::thread::Builder::new().name("bounded-output-writer".to_string()).spawn(
            move || {
                use std::io::Write as _;
                // A command that exits without reading all of it is not an
                // error of the writer: its exit status says what happened.
                let _ = stdin.write_all(&input);
            },
        );
        if let Err(error) = spawned {
            end_and_reap(&mut child, grace);
            return Err(BoundedOutputError::Spawn(error));
        }
    }

    // Drain both pipes on helper threads so a chatty child cannot block on a
    // full pipe. A reader ends when every holder of its pipe has closed it;
    // after a group kill that is everyone but a member that left the group.
    // Each reader reports its stream's bytes and whether it stopped at the
    // output limit (it then reads no further, and the command is ended).
    let (sender, receiver) = mpsc::channel::<(usize, Vec<u8>, bool)>();
    let mut pending = 0usize;
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
    ];
    for (index, stream) in streams.into_iter().enumerate() {
        let Some(mut stream) = stream else { continue };
        let sender = sender.clone();
        let limit = extras.max_output;
        let spawned = std::thread::Builder::new().name("bounded-output-reader".to_string()).spawn(
            move || {
                let mut buffer = Vec::new();
                // A read error ends the stream; whatever arrived is kept.
                let overflowed = match limit {
                    // One byte past the limit is enough to know it was
                    // exceeded.
                    Some(limit) => {
                        let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
                        let _ = stream.by_ref().take(cap).read_to_end(&mut buffer);
                        buffer.len() > limit
                    }
                    None => {
                        let _ = stream.read_to_end(&mut buffer);
                        false
                    }
                };
                let _ = sender.send((index, buffer, overflowed));
            },
        );
        match spawned {
            Ok(_) => pending += 1,
            Err(error) => {
                end_and_reap(&mut child, grace);
                return Err(BoundedOutputError::Spawn(error));
            }
        }
    }
    drop(sender);

    let mut collected: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    while pending > 0 {
        match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((_, _, true)) => {
                end_and_reap(&mut child, grace);
                return Err(BoundedOutputError::OutputTooLarge(
                    extras.max_output.unwrap_or_default(),
                ));
            }
            Ok((index, buffer, false)) => {
                collected[index] = buffer;
                pending -= 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                end_and_reap(&mut child, grace);
                return Err(BoundedOutputError::TimedOut(timeout));
            }
            // Every reader has reported (or died); nothing more will arrive.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let [stdout, stderr] = collected;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) if Instant::now() >= deadline => {
                end_and_reap(&mut child, grace);
                return Err(BoundedOutputError::TimedOut(timeout));
            }
            Ok(None) => std::thread::sleep(EXIT_POLL_INTERVAL),
            Err(error) => {
                end_and_reap(&mut child, grace);
                return Err(BoundedOutputError::Wait(error));
            }
        }
    }
}

/// End `child` at its time limit: gracefully when `grace` is set
/// ([`BoundedRun::termination_grace`]), else at once ([`kill_and_reap`]).
fn end_and_reap(child: &mut Child, grace: Option<Duration>) {
    if let Some(grace) = grace {
        terminate_group(child, grace);
    }
    kill_and_reap(child);
}

/// Send `SIGTERM` to `child`'s process group and wait up to `grace` for the
/// leader to exit, without reaping it (`waitid` with `WNOWAIT`;
/// <https://man7.org/linux/man-pages/man2/waitid.2.html>), so its PID keeps
/// naming the group for the `SIGKILL` [`kill_and_reap`] sends after it to
/// whatever is left (a member still cleaning up). Elsewhere a no-op.
fn terminate_group(child: &Child, grace: Duration) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Ok(leader) = libc::pid_t::try_from(child.id()) {
        if leader > 1 {
            // SAFETY: as in `kill_and_reap`: `leader` is this process's
            // unreaped child and its group's leader.
            unsafe {
                libc::kill(-leader, libc::SIGTERM);
            }
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                // SAFETY: `waitid` writes only into `info`, which lives on
                // this frame; `WNOWAIT` leaves the child unreaped.
                let exited = unsafe {
                    let mut info: libc::siginfo_t = std::mem::zeroed();
                    libc::waitid(
                        libc::P_PID,
                        leader as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    ) == 0
                        && info.si_pid() != 0
                };
                if exited {
                    return;
                }
                std::thread::sleep(EXIT_POLL_INTERVAL);
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (child, grace);
}

/// Kill `child` — on Unix its whole process group first — and reap it.
///
/// Called only while `child` has not been reaped (see the module
/// documentation), so its PID still names its group.
fn kill_and_reap(child: &mut Child) {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Ok(leader) = libc::pid_t::try_from(child.id()) {
        if leader > 1 {
            // SAFETY: `leader` is this process's unreaped child and the leader
            // of the group it was spawned into (`process_group(0)`, or the
            // group `setsid` made it lead), so the
            // group ID names no other group. A group whose members have all
            // exited answers ESRCH (Linux) or EPERM (Darwin, zombies only);
            // either way there is nothing left to signal.
            unsafe {
                libc::kill(-leader, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The asynchronous counterpart of [`output_within`], for a
/// [`tokio::process::Command`].
///
/// The probe runs with stdin from `/dev/null` and, on Unix, as the leader of
/// a process group of its own. One that does not exit and close its output in
/// time is killed — on Linux and macOS the whole group, so an npm or shell
/// shim's payload dies with it — and reaped. The same kill happens when the
/// caller drops the future early (its own, shorter timeout, or an aborted
/// task).
#[cfg(any(feature = "tokio", test))]
pub async fn output_within_async(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<Output, BoundedOutputError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let probe = async move {
        let mut child = command.spawn().map_err(BoundedOutputError::Spawn)?;
        // Declared after `child`, so on an early drop it fires first, while
        // the leader is still unreaped and its PID still names the group.
        let mut group = GroupKillOnDrop(child.id());
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // The pipes first: a shim that exits while its payload keeps them
        // open is still waited on (and so still bounded).
        let (stdout, stderr) = tokio::join!(read_to_end(stdout), read_to_end(stderr));
        let status = child.wait().await.map_err(BoundedOutputError::Wait)?;
        // Reaped: the PID may be recycled from here on.
        group.0.take();
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    };
    tokio::time::timeout(timeout, probe)
        .await
        .unwrap_or(Err(BoundedOutputError::TimedOut(timeout)))
}

/// [`output_within_async`] for a probe of an installed tool: a failure is a
/// [`ProbeError`] naming the command line.
#[cfg(any(feature = "tokio", test))]
pub async fn probe_output_async(
    command: tokio::process::Command,
    timeout: Duration,
) -> Result<Output, ProbeError> {
    let std_command = command.as_std();
    let probe = render_command_line(std_command.get_program(), std_command.get_args());
    output_within_async(command, timeout)
        .await
        .map_err(|source| ProbeError { probe, source })
}

/// `SIGKILL`s the probe's process group when dropped while it holds the
/// leader's PID, i.e. before the leader was reaped.
#[cfg(any(feature = "tokio", test))]
struct GroupKillOnDrop(Option<u32>);

#[cfg(any(feature = "tokio", test))]
impl Drop for GroupKillOnDrop {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(leader) = self.0.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
            if leader > 1 {
                // SAFETY: `leader` is this process's unreaped child (the guard
                // is disarmed right after the reap) and the leader of the group
                // it was spawned into, so the ID names no other group. A group
                // whose members all exited answers ESRCH (Linux) or EPERM
                // (Darwin).
                unsafe {
                    libc::kill(-leader, libc::SIGKILL);
                }
            }
        }
    }
}

#[cfg(any(feature = "tokio", test))]
async fn read_to_end<R: tokio::io::AsyncRead + Unpin>(stream: Option<R>) -> Vec<u8> {
    use tokio::io::AsyncReadExt as _;
    let mut buffer = Vec::new();
    if let Some(mut stream) = stream {
        // A read error ends the stream; whatever arrived is kept.
        let _ = stream.read_to_end(&mut buffer).await;
    }
    buffer
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script);
        command
    }

    fn process_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks for existence and permission.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn a_prompt_answer_is_returned() {
        let output = output_within(
            shell("echo 'tool 1.2.3'; echo warn >&2; exit 3"),
            Duration::from_secs(30),
        )
        .expect("the command answers");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "tool 1.2.3\n");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "warn\n");
        assert_eq!(output.status.code(), Some(3));
    }

    /// A detached command leads a session of its own (so it has no
    /// controlling terminal), reads `/dev/null` as stdin, and still answers
    /// its output; a detached command that hangs is killed at the deadline.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_detached_command_leads_its_own_session_without_a_terminal() {
        // Field 6 of /proc/<pid>/stat is the session id
        // (https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html); the
        // shell's comm has no spaces, so whitespace splitting is exact.
        let output = output_within_detached(
            shell("set -- $(cat /proc/$$/stat); echo \"$1 $6\"; cat; ( : </dev/tty ) 2>/dev/null && echo tty || echo no-tty"),
            Duration::from_secs(30),
        )
        .expect("the command answers");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut lines = stdout.lines();
        let ids: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
        assert_eq!(ids.len(), 2, "{stdout}");
        assert_eq!(
            ids[0], ids[1],
            "the command is its session's leader: {stdout}"
        );
        assert_eq!(lines.next(), Some("no-tty"), "{stdout}");

        let error = output_within_detached(shell("sleep 30"), Duration::from_millis(200))
            .expect_err("a hung detached command is killed");
        assert!(matches!(error, BoundedOutputError::TimedOut(_)), "{error}");
    }

    /// A low-priority detached command runs 10 niceness steps below its
    /// parent (field 19 of `/proc/<pid>/stat`) in the idle I/O class (read
    /// back with `ioprio_get(2)` while it runs), and still answers.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_low_priority_command_runs_niced_in_the_idle_io_class() {
        fn niceness(stat: &str) -> i64 {
            // The comm field (2) may hold spaces; the fields after its `)` do not.
            let after = stat.rsplit_once(')').map(|(_, rest)| rest).unwrap_or_default();
            // Field 19 is the 17th after the comm.
            after
                .split_whitespace()
                .nth(16)
                .and_then(|n| n.parse().ok())
                .expect("nice field")
        }
        let parent = niceness(&std::fs::read_to_string("/proc/self/stat").expect("own stat"));
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("pid");
        let script = format!(
            "echo $$ > '{}'; cat /proc/$$/stat; sleep 1",
            pid_file.display()
        );
        let runner = std::thread::spawn(move || {
            output_within_detached_at_low_priority(shell(&script), Duration::from_secs(30))
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid: libc::c_long = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the command never started");
            std::thread::sleep(Duration::from_millis(10));
        };
        // SAFETY: `ioprio_get(IOPRIO_WHO_PROCESS, pid)` reads a priority.
        let ioprio = unsafe { libc::syscall(libc::SYS_ioprio_get, 1 as libc::c_long, pid) };
        let output = runner.join().expect("runner").expect("the command answers");
        let child = niceness(&String::from_utf8_lossy(&output.stdout));
        assert_eq!(child, (parent + 10).min(19), "parent niceness {parent}");
        assert_eq!(ioprio >> 13, 3, "the idle I/O class (ioprio {ioprio})");
    }

    /// `BoundedRun::input` reaches the command's stdin, which is then closed
    /// (so `cat` ends); a command that reads none of a large input neither
    /// blocks the caller nor fails.
    #[test]
    #[serial_test::parallel(process_state)]
    fn bounded_input_reaches_stdin_and_is_closed() {
        let run = BoundedRun {
            detached: true,
            input: Some(b"diff --git a/x b/x\n".to_vec()),
            ..BoundedRun::default()
        };
        let output = output_with(shell("cat"), Duration::from_secs(30), &run).expect("cat answers");
        assert_eq!(output.stdout, b"diff --git a/x b/x\n");
        let unread = BoundedRun {
            input: Some(vec![b'x'; 4 * 1024 * 1024]),
            ..BoundedRun::default()
        };
        let output = output_with(shell("exit 0"), Duration::from_secs(30), &unread)
            .expect("a command that reads nothing still answers");
        assert!(output.status.success());
    }

    /// A command that prints more than `BoundedRun::max_output` is ended at
    /// once (long before its time limit) with `OutputTooLarge`; one that
    /// prints exactly the limit answers normally.
    #[test]
    #[serial_test::parallel(process_state)]
    fn output_past_the_limit_ends_the_command() {
        let limited = BoundedRun {
            detached: true,
            max_output: Some(1024),
            ..BoundedRun::default()
        };
        let started = Instant::now();
        let error = output_with(shell("yes"), Duration::from_secs(30), &limited)
            .expect_err("yes prints forever");
        assert!(
            matches!(error, BoundedOutputError::OutputTooLarge(1024)),
            "{error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let exact = output_with(
            shell("head -c 1024 /dev/zero"),
            Duration::from_secs(30),
            &limited,
        )
        .expect("exactly the limit");
        assert_eq!(exact.stdout.len(), 1024);
        let on_stderr = output_with(shell("yes >&2"), Duration::from_secs(30), &limited)
            .expect_err("stderr is limited too");
        assert!(
            matches!(on_stderr, BoundedOutputError::OutputTooLarge(_)),
            "{on_stderr}"
        );
    }

    /// With a termination grace, a command at its limit gets `SIGTERM` and
    /// removes its lock file before it is killed; without one it is killed
    /// at once and the lock file stays (what a `SIGKILL`ed Git leaves).
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_termination_grace_lets_a_timed_out_command_remove_its_lock_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (grace, expect_removed) in [(Some(Duration::from_secs(5)), true), (None, false)] {
            let lock = dir.path().join(format!("held-{expect_removed}.lock"));
            let script = format!(
                "trap 'rm -f \"{lock}\"; exit 143' TERM; : > \"{lock}\"; sleep 30 & wait",
                lock = lock.display()
            );
            let run = BoundedRun {
                detached: true,
                termination_grace: grace,
                ..BoundedRun::default()
            };
            let started = Instant::now();
            let error = output_with(shell(&script), Duration::from_millis(500), &run)
                .expect_err("the command hangs");
            assert!(matches!(error, BoundedOutputError::TimedOut(_)), "{error}");
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{:?}",
                started.elapsed()
            );
            assert_eq!(!lock.exists(), expect_removed, "grace {grace:?}");
        }
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn a_missing_binary_is_a_spawn_error() {
        let error = output_within(
            Command::new("/nonexistent/agent-harbor-probe"),
            Duration::from_secs(5),
        )
        .expect_err("nothing to run");
        match error {
            BoundedOutputError::Spawn(source) => {
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("expected a spawn error, got {other:?}"),
        }
    }

    /// A shim that starts a payload and waits on it — the shape of an npm
    /// launcher whose payload hangs — is timed out promptly, and both the shim
    /// and the payload are killed.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_hung_probe_and_its_grandchild_are_killed_at_the_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!(
            "sleep 600 & echo $! > '{}'; wait",
            pid_file.to_string_lossy()
        );
        let started = Instant::now();
        let error =
            output_within(shell(&script), Duration::from_millis(500)).expect_err("the probe hangs");
        let elapsed = started.elapsed();
        assert!(
            matches!(error, BoundedOutputError::TimedOut(limit) if limit == Duration::from_millis(500)),
            "expected a timeout, got {error:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "returned after {elapsed:?}"
        );

        let grandchild: i32 = std::fs::read_to_string(&pid_file)
            .expect("the shim recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        // The payload was reparented when the shim died; give the kernel a
        // moment to deliver the group SIGKILL and its new parent to reap it.
        let gone_by = Instant::now() + Duration::from_secs(10);
        while process_alive(grandchild) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process_alive(grandchild),
            "the payload {grandchild} survived the probe's timeout"
        );
    }

    /// A shim that exits at once while a background payload keeps stdout open
    /// is timed out too (and the payload killed), rather than waiting for the
    /// payload to close the pipe.
    #[test]
    #[serial_test::parallel(process_state)]
    fn an_exited_shim_whose_payload_holds_the_pipe_is_timed_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let script = format!(
            "sleep 600 & echo $! > '{}'; exit 0",
            pid_file.to_string_lossy()
        );
        let started = Instant::now();
        let error = output_within(shell(&script), Duration::from_millis(500))
            .expect_err("the payload holds stdout open");
        assert!(
            matches!(error, BoundedOutputError::TimedOut(_)),
            "got {error:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let payload: i32 = std::fs::read_to_string(&pid_file)
            .expect("the shim recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        let gone_by = Instant::now() + Duration::from_secs(10);
        while process_alive(payload) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process_alive(payload),
            "the payload {payload} survived the probe's timeout"
        );
    }

    fn wait_until_gone(pid: i32) -> bool {
        let gone_by = Instant::now() + Duration::from_secs(10);
        while process_alive(pid) && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        !process_alive(pid)
    }

    fn recorded_pid(pid_file: &std::path::Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pid) =
                std::fs::read_to_string(pid_file).ok().and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "the shim did not record its payload"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A probe that hangs is an error naming the probed command line, so the
    /// user can tell which installed tool does not answer.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_timed_out_probe_names_the_command_line() {
        let error = probe_output(shell("sleep 600"), Duration::from_millis(300))
            .expect_err("the probe hangs");
        assert!(error.is_timeout(), "{error:?}");
        assert!(!error.is_not_found());
        assert_eq!(error.probe, "/bin/sh -c sleep 600");
        assert_eq!(
            error.to_string(),
            "`/bin/sh -c sleep 600` did not answer within 0.3s and was killed"
        );
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn a_missing_probe_is_not_found_and_named() {
        let mut command = Command::new("/nonexistent/agent-harbor-probe");
        command.arg("--version");
        let error = probe_output(command, Duration::from_secs(5)).expect_err("nothing to run");
        assert!(error.is_not_found(), "{error:?}");
        assert!(
            error
                .to_string()
                .starts_with("`/nonexistent/agent-harbor-probe --version` could not be started"),
            "{error}"
        );
    }

    fn async_shell(script: &str) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.arg("-c").arg(script);
        command
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|error| panic!("a runtime: {error}"))
            .block_on(future)
    }

    #[test]
    #[serial_test::parallel(process_state)]
    fn an_async_probe_returns_the_answer() {
        let output = block_on(probe_output_async(
            async_shell("echo 'tool 1.2.3'; echo warn >&2; exit 3"),
            Duration::from_secs(30),
        ))
        .expect("the command answers");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "tool 1.2.3\n");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "warn\n");
        assert_eq!(output.status.code(), Some(3));
    }

    /// The asynchronous probe kills the shim and its payload at the deadline
    /// and names the command line.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_hung_async_probe_and_its_payload_are_killed_at_the_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let script = format!("sleep 600 & echo $! > '{}'; wait", pid_file.display());
        let started = Instant::now();
        let error = block_on(probe_output_async(
            async_shell(&script),
            Duration::from_millis(500),
        ))
        .expect_err("the probe hangs");
        assert!(error.is_timeout(), "{error:?}");
        assert!(
            error.to_string().contains("did not answer within 0.5s"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let payload = recorded_pid(&pid_file);
        assert!(
            wait_until_gone(payload),
            "the payload {payload} survived the probe's timeout"
        );
    }

    /// A caller that drops the probe future early (its own, shorter timeout)
    /// still gets the shim and its payload killed.
    #[test]
    #[serial_test::parallel(process_state)]
    fn an_abandoned_async_probe_is_killed_with_its_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let script = format!("sleep 600 & echo $! > '{}'; wait", pid_file.display());
        let pid_file_for_wait = pid_file.clone();
        block_on(async move {
            let probe = output_within_async(async_shell(&script), Duration::from_secs(600));
            let recorded = async {
                while !pid_file_for_wait.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                result = probe => panic!("the probe finished: {result:?}"),
                () = recorded => {}
            }
        });
        let payload = recorded_pid(&pid_file);
        assert!(
            wait_until_gone(payload),
            "the payload {payload} survived the abandoned probe"
        );
    }
}
