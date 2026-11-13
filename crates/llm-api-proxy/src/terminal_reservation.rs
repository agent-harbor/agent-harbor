// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capture wrapper (`raw-tls-mitm-launch --inherit-child-stdio`) shares
//! the agent's terminal and reserves its stderr while the agent runs
//! (`ah_logging::reserve_stderr`): ah-logging's notices wait for the agent's
//! exit. A wrapper that exits because of a stop (`SIGTERM`, `SIGINT`,
//! `SIGHUP`) is leaving a terminal that is being shut down or interrupted, so
//! the notices kept until then go to the log file instead. A `SIGTERM` or
//! `SIGHUP` received is always a stop: it is what a session stop, a
//! supervisor or a closed terminal sends, even when the agent traps or
//! survives it. A `SIGINT` the wrapper outlives is not one: when the agent
//! survives it (a Ctrl-C an interactive agent handles) and later exits
//! normally, the notices go to stderr after its exit, as without a signal
//! (specs/LLM-Request-Capture.md "The wrapper's own log").
//!
//! Where the wrapper passes stops on to the agent and outlives them (the local
//! launch and the device relay on Linux and macOS, [`run_agent_as_stand_in`]),
//! it ends the reservation after the agent's exit, into the log file only when
//! it exits because of a stop ([`exits_because_of_a_stop`]). Where it does not
//! (both on other Unix platforms), the stop ends the wrapper at once:
//! [`KeptNoticesOnStop`] writes the notices first.

/// End the wrapper's stderr reservation once the agent has exited: when the
/// wrapper exits because of a stop (`stopped`), the kept notices go to the
/// log file; otherwise to stderr, which is the operator's again.
pub fn end_reservation(reservation: Option<ah_logging::StderrReservation>, stopped: bool) {
    match reservation {
        Some(reservation) if stopped => reservation.end_into_log_file(),
        reservation => drop(reservation),
    }
}

/// The local launch on Linux and macOS: run `agent` as this process's stand-in
/// (`ah_proc_contain::forward_signals::run_as_stand_in`), which passes stops
/// on to it, then end `reservation` ([`end_reservation`]): into the log file
/// when this process exits because of a stop ([`exits_because_of_a_stop`]),
/// else to stderr. Returns the exit code to report for the agent. Blocking,
/// on a thread that lives until it returns (see `run_as_stand_in`).
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn run_agent_as_stand_in(
    agent: &mut std::process::Command,
    reservation: Option<ah_logging::StderrReservation>,
) -> std::io::Result<i32> {
    use ah_proc_contain::forward_signals;
    let status = forward_signals::run_as_stand_in(agent)?;
    let exit_code = forward_signals::stand_in_exit_code(status);
    let stopped = exits_because_of_a_stop(
        &forward_signals::termination_signals_received_while_forwarding(),
        exit_code,
    );
    end_reservation(reservation, stopped);
    Ok(exit_code)
}

/// The stops a wrapper sharing the agent's terminal handles.
#[cfg(unix)]
const STOPS: [libc::c_int; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];

/// Whether a wrapper that passed stops on to the agent and outlived them
/// exits because of one (`received` holds every stop it received while the
/// agent ran). A received `SIGTERM` or `SIGHUP` always makes it one, however
/// the agent ended: a session stop or a supervisor sends `SIGTERM` (and
/// escalates to `SIGKILL`), a closed terminal sends `SIGHUP`, and the
/// terminal is then being shut down even when the agent traps the signal
/// and exits on its own. After only a `SIGINT` it is one when the wrapper
/// exits with `exit_code` `128 + N` for a stop `N`, because the agent ended
/// on a stop too (killed by one, or exiting with the code a shell reports
/// for that); an agent that survived the Ctrl-C and later exited on its own
/// leaves another code, and the wrapper, which outlived it, then exits as
/// without one.
#[cfg(unix)]
pub fn exits_because_of_a_stop(received: &[libc::c_int], exit_code: i32) -> bool {
    if received.contains(&libc::SIGTERM) || received.contains(&libc::SIGHUP) {
        return true;
    }
    !received.is_empty() && STOPS.iter().any(|stop| exit_code == 128 + stop)
}

#[cfg(unix)]
pub use stop_signals::KeptNoticesOnStop;

#[cfg(unix)]
mod stop_signals {
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    use super::STOPS;

    /// The write end of the pipe the handler wakes the watcher thread
    /// through; `-1` until the first [`KeptNoticesOnStop`] is installed.
    /// Neither end is ever closed, nor the watcher stopped: a handler that
    /// started before the handlers were removed may still write to it, and a
    /// closed descriptor's number could by then name another file.
    static WAKE: AtomicI32 = AtomicI32::new(-1);
    /// The process that installed the handlers.
    static INSTALLER: AtomicI32 = AtomicI32::new(0);
    /// Whether a [`KeptNoticesOnStop`] is alive.
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    /// Serialises the creation of the pipe and its watcher.
    static WATCHER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The default action of `signal`, now: what the process would have done
    /// without the handler. Async-signal-safe.
    fn take_default_action(signal: libc::c_int) {
        // SAFETY: plain syscalls with integer arguments.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::kill(libc::getpid(), signal);
        }
    }

    extern "C" fn on_stop(signal: libc::c_int) {
        // Async-signal-safe only: atomics, getpid, write, signal, kill.
        // SAFETY: plain syscalls; the byte outlives the call.
        unsafe {
            let wake = WAKE.load(Ordering::SeqCst);
            if libc::getpid() != INSTALLER.load(Ordering::SeqCst) || wake < 0 {
                // A forked child between `fork` and `exec`: as without one.
                take_default_action(signal);
                return;
            }
            let byte = signal as u8;
            if libc::write(wake, (&raw const byte).cast(), 1) != 1 {
                take_default_action(signal);
            }
        }
    }

    /// A pipe whose ends are closed on `exec` and whose write end never
    /// blocks: the handler must not block on a full pipe.
    fn wake_pipe() -> std::io::Result<[libc::c_int; 2]> {
        let mut fds = [0 as libc::c_int; 2];
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: a two-element array, as pipe2(2) takes.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            // SAFETY: a two-element array, as pipe(2) takes; then flags on
            // the descriptors it made.
            unsafe {
                if libc::pipe(fds.as_mut_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
                libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        // SAFETY: flags on the write end made above.
        unsafe {
            let flags = libc::fcntl(fds[1], libc::F_GETFL);
            libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        Ok(fds)
    }

    /// Start the watcher thread and its pipe, once per process.
    fn ensure_watcher() -> std::io::Result<()> {
        let _creating = WATCHER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if WAKE.load(Ordering::SeqCst) >= 0 {
            return Ok(());
        }
        let [watch, wake] = wake_pipe()?;
        let spawned = std::thread::Builder::new()
            .name("kept-notices-on-stop".to_string())
            .spawn(move || watch_for_stops(watch));
        if let Err(error) = spawned {
            // SAFETY: the descriptors made above, never published.
            unsafe {
                libc::close(watch);
                libc::close(wake);
            }
            return Err(error);
        }
        WAKE.store(wake, Ordering::SeqCst);
        Ok(())
    }

    /// While alive, `SIGHUP`, `SIGINT` and `SIGTERM` write the notices
    /// ah-logging kept while stderr is reserved to the log file
    /// (`ah_logging::write_kept_notices_to_log_file`), then take their
    /// default action, which ends the process as it did without this. A
    /// signal ignored when it is installed (`nohup`) stays ignored. The
    /// previous dispositions are restored when it is dropped. One at a time
    /// per process.
    ///
    /// The handler only wakes a watcher thread through a pipe; the thread
    /// writes the notices (file I/O is not async-signal-safe) and then
    /// re-sends the signal with its default action. A signal the handler
    /// caught is always acted on, even when the value is dropped meanwhile:
    /// it ends the process, as it would have without the handler.
    pub struct KeptNoticesOnStop {
        previous: Vec<(libc::c_int, libc::sigaction)>,
    }

    impl KeptNoticesOnStop {
        /// Install the handlers.
        pub fn install() -> std::io::Result<Self> {
            if INSTALLED
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "the stop handlers of a reserved terminal are already installed",
                ));
            }
            // From here on, dropping `installed` restores what it changed.
            let mut installed = Self {
                previous: Vec::with_capacity(STOPS.len()),
            };
            ensure_watcher()?;
            INSTALLER.store(std::process::id() as i32, Ordering::SeqCst);
            for signal in STOPS {
                // SAFETY: a zeroed sigaction is a valid starting point; the
                // handler only makes async-signal-safe calls.
                unsafe {
                    let mut old: libc::sigaction = std::mem::zeroed();
                    if libc::sigaction(signal, std::ptr::null(), &mut old) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if old.sa_sigaction == libc::SIG_IGN {
                        // Ignored it stays, and the agent inherits it so.
                        continue;
                    }
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = on_stop as *const () as usize;
                    action.sa_flags = libc::SA_RESTART;
                    libc::sigemptyset(&mut action.sa_mask);
                    if libc::sigaction(signal, &action, &mut old) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    installed.previous.push((signal, old));
                }
            }
            Ok(installed)
        }

        /// [`Self::install`] for a launch whose stderr is `reserved`; `None`
        /// without a reservation. A failure is logged: the signals then keep
        /// their default action, and the notices kept when one arrives are
        /// lost, as before.
        pub fn while_reserved(reserved: bool) -> Option<Self> {
            if !reserved {
                return None;
            }
            match Self::install() {
                Ok(installed) => Some(installed),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "cannot handle stop signals while the agent runs; notices kept from \
                         its terminal are lost if one ends this process"
                    );
                    None
                }
            }
        }
    }

    /// The watcher thread: on each stop the handler reports, the kept
    /// notices go to the log file and the signal takes its default action.
    fn watch_for_stops(watch: libc::c_int) {
        loop {
            let mut byte = 0u8;
            // SAFETY: a one-byte buffer on this stack.
            let read = unsafe { libc::read(watch, (&raw mut byte).cast(), 1) };
            if read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            if read != 1 {
                return;
            }
            ah_logging::write_kept_notices_to_log_file();
            take_default_action(libc::c_int::from(byte));
        }
    }

    impl Drop for KeptNoticesOnStop {
        fn drop(&mut self) {
            for (signal, old) in &self.previous {
                // SAFETY: restoring the disposition sigaction returned.
                unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
            }
            INSTALLED.store(false, Ordering::SeqCst);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    //! Each test re-runs itself as a child that logs to a file whose size
    //! limit one record exceeds, so ah-logging keeps the notice of an omitted
    //! oversized record while the child's stderr is reserved. No mock: the
    //! child uses the real file logging, the real reservation and real
    //! signals.

    use ah_process_output::ReliableOutput;
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::Path;
    use std::process::{Command, Output};

    const CHILD_SCENARIO: &str = "AH_TEST_TERMINAL_RESERVATION_SCENARIO";
    const CHILD_LOG: &str = "AH_TEST_TERMINAL_RESERVATION_LOG";
    const MAX_FILE_SIZE: u64 = 512;
    /// The notice ah-logging keeps (and the log file's own marker, which is
    /// worded differently: "oversized log record omitted").
    const NOTICE: &str = "omitted oversized log record";

    fn wait_for_log(log: &Path, needle: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if std::fs::read_to_string(log).is_ok_and(|text| text.contains(needle)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn child(scenario: &str, log: &Path) -> ! {
        let guard = ah_logging::init_to_file_with_config(
            "terminal-reservation-test",
            ah_logging::Level::INFO,
            ah_logging::LogFormat::Plaintext,
            log,
            ah_logging::FileLoggingConfig {
                max_file_size_bytes: MAX_FILE_SIZE,
                retained_files: 2,
            },
        )
        .expect("file logging");
        let reservation = ah_logging::reserve_stderr();
        tracing::info!("{}", "x".repeat(4 * MAX_FILE_SIZE as usize));
        wait_for_log(log, "oversized log record omitted");
        match scenario {
            "signal" => {
                // A second launch's handlers reuse the first one's watcher.
                drop(super::KeptNoticesOnStop::install().expect("install"));
                let _stop = super::KeptNoticesOnStop::install().expect("install again");
                // SAFETY: a plain signal to this process.
                unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
                std::thread::sleep(std::time::Duration::from_secs(10));
                drop(reservation);
                drop(guard);
                std::process::exit(0);
            }
            "stopped" => {
                super::end_reservation(Some(reservation), true);
                drop(guard);
                std::process::exit(0);
            }
            // The local launch on Linux and macOS: the stand-in agent is a
            // shell that stops its parent, this wrapper, which passes the
            // stop on.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            "agent-survives-sigint"
            | "agent-ends-on-sigterm"
            | "agent-killed-after-sigterm"
            | "agent-killed-after-sigint-then-sigterm"
            | "agent-traps-sigterm"
            | "agent-survives-sighup" => {
                let script = match scenario {
                    // Ignores the SIGINT it is passed and exits normally.
                    "agent-survives-sigint" => "trap '' INT; kill -INT $PPID; sleep 0.5; exit 0",
                    // Ends on the SIGTERM it is passed.
                    "agent-ends-on-sigterm" => "kill -TERM $PPID; exec sleep 30",
                    // Survives the Ctrl-C it is passed, as an interactive
                    // agent does, then ignores the SIGTERM of a session stop
                    // and is killed by SIGKILL, as a supervisor escalates.
                    "agent-killed-after-sigint-then-sigterm" => {
                        "trap '' INT TERM; kill -INT $PPID; sleep 0.3; kill -TERM $PPID; \
                         sleep 0.5; kill -KILL $$"
                    }
                    // Traps the SIGTERM it is passed and exits 0 on its own.
                    "agent-traps-sigterm" => {
                        "trap 'exit 0' TERM; kill -TERM $PPID; while :; do sleep 0.05; done"
                    }
                    // Survives the SIGHUP it is passed, then exits 0 later.
                    "agent-survives-sighup" => "trap '' HUP; kill -HUP $PPID; sleep 0.5; exit 0",
                    // Ignores the SIGTERM it is passed, then is killed by
                    // SIGKILL, as a supervisor escalates.
                    _ => "trap '' TERM; kill -TERM $PPID; sleep 0.5; kill -KILL $$",
                };
                let mut agent = Command::new("sh");
                agent.args(["-c", script]);
                let code = super::run_agent_as_stand_in(&mut agent, Some(reservation))
                    .expect("the agent runs");
                drop(guard);
                std::process::exit(code);
            }
            other => panic!("unknown scenario {other}"),
        }
    }

    fn run_child(test_name: &str, scenario: &str, log: &Path) -> Output {
        Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", test_name, "--test-threads=1", "--nocapture"])
            .env(CHILD_SCENARIO, scenario)
            .env(CHILD_LOG, log)
            .env_remove("RUST_LOG")
            .reliable_output()
            .expect("the child runs")
    }

    fn child_if_asked() {
        if let (Some(scenario), Some(log)) = (
            std::env::var_os(CHILD_SCENARIO),
            std::env::var_os(CHILD_LOG),
        ) {
            child(&scenario.to_string_lossy(), Path::new(&log));
        }
    }

    fn assert_notice_in_log_not_on_stderr(output: &Output, log: &Path) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains(NOTICE),
            "the kept notice is not on the agent's terminal:\n{stderr}"
        );
        let text = std::fs::read_to_string(log).unwrap_or_default();
        assert!(
            text.lines().any(|line| line.contains(NOTICE)),
            "the kept notice is in the log file:\n{text}"
        );
    }

    /// Where the wrapper does not pass stops on to the agent (the device
    /// relay; the local launch off Linux), a `SIGTERM` while the agent runs
    /// ends the wrapper as before, but the notices it kept are written to its
    /// log file first, not to the agent's terminal.
    #[test]
    fn a_stop_signal_while_reserved_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::a_stop_signal_while_reserved_writes_the_kept_notices_to_the_log_file",
            "signal",
            &log,
        );
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGTERM),
            "the stop still ends the wrapper: {output:?}"
        );
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// Where the wrapper passes stops on (the local launch on Linux), it
    /// outlives the stop until the agent exits; a reservation ended after a
    /// stop writes the kept notices to the log file, not to the terminal.
    #[test]
    fn a_reservation_ended_by_a_stop_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::a_reservation_ended_by_a_stop_writes_the_kept_notices_to_the_log_file",
            "stopped",
            &log,
        );
        assert!(output.status.success(), "the child succeeds: {output:?}");
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// A Ctrl-C the agent survives is not a stop: the local launch on Linux
    /// passes the `SIGINT` on, the agent handles it and later exits normally,
    /// and the wrapper, which never stopped, writes the kept notices to
    /// stderr after the agent's exit, as without a signal.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_sigint_the_agent_survives_leaves_the_kept_notices_for_stderr() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::a_sigint_the_agent_survives_leaves_the_kept_notices_for_stderr",
            "agent-survives-sigint",
            &log,
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "the wrapper exits with the agent's code: {output:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.lines().any(|line| line.contains(NOTICE)),
            "the kept notice is on stderr after the agent's exit:\n{stderr}"
        );
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !text.lines().any(|line| line.contains(NOTICE)),
            "the kept notice is not in the log file:\n{text}"
        );
    }

    /// A stop the local launch on Linux passes on and the agent ends on ends
    /// the wrapper too (it exits with `128 + SIGTERM`): the kept notices go
    /// to the log file, not to the terminal being shut down.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_stop_the_agent_ends_on_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::a_stop_the_agent_ends_on_writes_the_kept_notices_to_the_log_file",
            "agent-ends-on-sigterm",
            &log,
        );
        assert_eq!(
            output.status.code(),
            Some(128 + libc::SIGTERM),
            "the wrapper reports the agent's end on the stop: {output:?}"
        );
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// A `SIGTERM` the agent traps, exiting 0 on its own, is still a stop:
    /// it is what a session stop or a supervisor sends, so the terminal is
    /// being shut down, and the kept notices go to the log file.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_sigterm_the_agent_traps_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::a_sigterm_the_agent_traps_writes_the_kept_notices_to_the_log_file",
            "agent-traps-sigterm",
            &log,
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "the wrapper exits with the agent's code: {output:?}"
        );
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// A `SIGHUP` the agent survives is still a stop: the terminal hung up,
    /// so stderr is probably gone, and the kept notices go to the log file.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_sighup_the_agent_survives_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::a_sighup_the_agent_survives_writes_the_kept_notices_to_the_log_file",
            "agent-survives-sighup",
            &log,
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "the wrapper exits with the agent's code: {output:?}"
        );
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// A received `SIGTERM` or `SIGHUP` is a stop whatever the exit code.
    /// After only a `SIGINT`, the wrapper exits because of a stop only when
    /// it exits with a stop's `128 + N`, whichever stop the agent ended on;
    /// with nothing received, never.
    #[test]
    fn a_sigterm_or_sighup_is_a_stop_and_a_sigint_only_with_a_stops_exit() {
        use super::exits_because_of_a_stop as stop;
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
            assert!(stop(&[libc::SIGINT], 128 + signal), "{signal}");
            assert!(!stop(&[], 128 + signal), "no stop received: {signal}");
        }
        for code in [0, 1, 2, 128, 128 + libc::SIGQUIT, 128 + libc::SIGKILL] {
            assert!(stop(&[libc::SIGTERM], code), "SIGTERM, exit code {code}");
            assert!(stop(&[libc::SIGHUP], code), "SIGHUP, exit code {code}");
            assert!(
                stop(&[libc::SIGINT, libc::SIGTERM], code),
                "SIGINT and SIGTERM, exit code {code}"
            );
            assert!(!stop(&[libc::SIGINT], code), "SIGINT, exit code {code}");
            assert!(!stop(&[], code), "nothing received, exit code {code}");
        }
    }

    /// An agent the local launch on Linux passed a `SIGTERM` on to, which
    /// survived it and was then killed by `SIGKILL` (a supervisor's
    /// TERM-then-KILL), ends the wrapper with 137, and the kept notices go to
    /// the log file, not to the terminal being shut down.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_agent_killed_after_a_sigterm_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::an_agent_killed_after_a_sigterm_writes_the_kept_notices_to_the_log_file",
            "agent-killed-after-sigterm",
            &log,
        );
        assert_eq!(
            output.status.code(),
            Some(128 + libc::SIGKILL),
            "the wrapper reports the agent's end on SIGKILL: {output:?}"
        );
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// The `SIGTERM` that makes an agent's 137 a stop need not be the first
    /// stop the wrapper received: an operator's Ctrl-C the agent survived,
    /// then a session stop's `SIGTERM` it ignored and a supervisor's
    /// `SIGKILL`, is the same TERM-then-KILL escalation, and the kept notices
    /// go to the log file, not to the terminal being shut down.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_agent_killed_after_a_sigint_then_a_sigterm_writes_the_kept_notices_to_the_log_file() {
        child_if_asked();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("wrapper.log");
        let output = run_child(
            "terminal_reservation::tests::an_agent_killed_after_a_sigint_then_a_sigterm_writes_the_kept_notices_to_the_log_file",
            "agent-killed-after-sigint-then-sigterm",
            &log,
        );
        assert_eq!(
            output.status.code(),
            Some(128 + libc::SIGKILL),
            "the wrapper reports the agent's end on SIGKILL: {output:?}"
        );
        assert_notice_in_log_not_on_stderr(&output, &log);
    }

    /// An agent killed by `SIGKILL` (exit `128 + 9`, 137) after the wrapper
    /// received a `SIGTERM` and passed it on was escalated from that stop
    /// (a supervisor's TERM-then-KILL), so the wrapper exits because of the
    /// stop, whether or not another stop came first. After only a `SIGINT`,
    /// or with no stop received, 137 is an exit as any other.
    #[test]
    fn a_sigkill_after_a_received_sigterm_is_a_stop() {
        use super::exits_because_of_a_stop as stop;
        let killed = 128 + libc::SIGKILL;
        assert!(stop(&[libc::SIGTERM], killed), "SIGTERM, then 137");
        assert!(
            stop(&[libc::SIGINT, libc::SIGTERM], killed),
            "SIGINT and SIGTERM, then 137"
        );
        assert!(!stop(&[libc::SIGINT], killed), "SIGINT, then 137");
        assert!(!stop(&[], killed), "no stop received, 137");
    }

    /// A signal ignored when the handlers are installed (`nohup`) stays
    /// ignored, and the dispositions are restored when they are removed.
    #[test]
    #[serial_test::serial(process_state)]
    fn an_ignored_stop_signal_stays_ignored() {
        let disposition = |signal| {
            // SAFETY: querying only.
            unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut current);
                current.sa_sigaction
            }
        };
        // SAFETY: plain syscalls on this test's own process.
        let previous = unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
        let installed = super::KeptNoticesOnStop::install().expect("install");
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
        assert_ne!(
            disposition(libc::SIGTERM),
            libc::SIG_DFL,
            "SIGTERM is handled while installed"
        );
        drop(installed);
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
        assert_eq!(disposition(libc::SIGTERM), libc::SIG_DFL);
        // SAFETY: as above.
        unsafe { libc::signal(libc::SIGHUP, previous) };
    }
}
