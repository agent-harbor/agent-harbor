// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The relay process: the agent's direct child, standing in for the command.
//!
//! The command-trace shim rewrote the agent's spawn of a command into
//! `ah-command-relay --exec <program> -- <argv…>`
//! ([`ah_command_trace_proto::command_relay`]). The relay then either
//!
//! * **runs the command in its own place** (`execve`, the same pid, nothing
//!   left between the agent and the command) when the command cannot be taken
//!   over ([`prepare`] says why: no takeover socket or one that does not
//!   answer, a Claude Code command that is not its Bash tool's — the
//!   `Monitor` tool reads a command's output through pipes as it is written —,
//!   a command sharing a controlling terminal it does not use for its
//!   standard streams, a standard stream another inherited descriptor
//!   duplicates); or
//! * **interposes**: it forks the [keeper](crate::keeper), which runs the
//!   command in a session of its own on descriptors of its own and relays
//!   between them and the agent's, and then waits, as the process the agent
//!   waits on, for one of:
//!   * the command's exit, which it **mirrors** — the same exit code, or
//!     death by the same signal ([`crate::signals::exit_like`]);
//!   * a takeover, after which it writes the `[AH-ANTI-HALT]` block to its
//!     standard output and **exits normally** with the synthetic code
//!     (`specs/Agent-Anti-Halting.md` § "What each harness waits for": the
//!     agent's direct child must exit normally with 119, never die by a
//!     signal).
//!
//! Meanwhile every signal a harness or a terminal sends it
//! ([`crate::signals::FORWARDED`]) is passed on to the command's process
//! group, which a group or tree signal aimed at the relay no longer reaches
//! by itself.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::time::{Duration, Instant};

use ah_command_trace_proto::command_relay::{
    QUIET_IN_RELAY, RELAY_SELECTION_ENV, SAVED_PREFIX, TAKEOVER_SOCKET_ENV, parse_relay_argv,
};

use crate::log::{LOG_ENV, Log};
use crate::protocol::{
    FrameReader, KeeperMessage, PROTOCOL_VERSION, RecorderMessage, ToKeeper, ToRelay, send,
};
use crate::signals::{FORWARDED, SignalPipe, SignalState, exit_like};
use crate::stdio::{StdioEntry, StdioKind, classify_standard, open_descriptors};

/// How long the relay waits for the recorder to answer its hello before it
/// runs the command in place.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the relay keeps trying to write the block to a standard output
/// nobody drains before it exits regardless.
const RELEASE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// The command the relay runs: the program the agent's spawn would have
/// executed, its argument vector and the environment it would have had.
#[derive(Debug, Clone)]
pub struct Invocation {
    /// The program's path.
    pub program: CString,
    /// Its argument vector, `argv[0]` included.
    pub argv: Vec<CString>,
    /// Its environment (`KEY=VALUE`), without the interposition selection
    /// variables.
    pub env: Vec<CString>,
}

/// Why the relay runs the command in place instead of interposing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPlace(pub String);

/// What [`prepare`] found: the command can be interposed on.
#[derive(Debug)]
pub struct Prepared {
    /// The relay's standard descriptors, classified.
    pub stdio: [StdioEntry; 3],
    /// The connection to the recorder's takeover socket, past its hello.
    pub recorder: OwnedFd,
    /// Whether the keeper gives the command a controlling terminal of its own
    /// ([`wants_controlling_terminal`]).
    pub controlling_terminal: bool,
}

/// The relay's `main`: never returns.
pub fn main() -> ! {
    // What the agent's `execve` left, captured by this crate's constructor
    // before the Rust runtime set `SIGPIPE` to `SIG_IGN`.
    let signals = SignalState::inherited();
    let log = Log::from_env();
    let args: Vec<Vec<u8>> = std::env::args_os().map(|arg| arg.as_bytes().to_vec()).collect();
    let Some((program, argv)) = parse_relay_argv(&args) else {
        let message = b"ah-command-relay: expected `--exec <program> -- <argv...>`\n";
        // SAFETY: writing a static message to standard error.
        unsafe { libc::write(2, message.as_ptr().cast(), message.len()) };
        // SAFETY: _exit has no preconditions.
        unsafe { libc::_exit(126) }
    };
    let takeover_socket = std::env::var_os(TAKEOVER_SOCKET_ENV);
    // Nothing **inside** a command is interposed on. (Removed from this
    // process's environment too, so the shim loaded here never rewrites a
    // spawn the command makes.)
    // The in-place marker goes too: an inherited one (this relay runs inside a
    // command another relay ran in place) would mark everything below it, and
    // the activity record counts only the outermost marked process.
    let in_place = ah_command_trace_proto::command_relay::IN_PLACE_ENV;
    for variable in RELAY_SELECTION_ENV.iter().chain([&LOG_ENV, &in_place]) {
        std::env::remove_var(variable);
    }
    // The shim silenced its own diagnostics for **this** process, because the
    // relay's standard error is the command's
    // (`ah_command_trace_proto::command_relay::quiet_relay_env`). The agent's
    // own setting is restored for the command alone: putting it back into
    // this process's environment would re-enable the shim's logging here —
    // its hook dispatch reads the variable lazily — and the chatter would
    // land in the command's output after all.
    let restored: Vec<(&str, Option<std::ffi::OsString>)> = QUIET_IN_RELAY
        .iter()
        .map(|name| {
            let saved = format!("{SAVED_PREFIX}{name}");
            let value = std::env::var_os(&saved);
            std::env::remove_var(&saved);
            (*name, value)
        })
        .collect();
    let mut env: Vec<CString> = std::env::vars_os()
        .filter(|(key, _)| !QUIET_IN_RELAY.iter().any(|name| key.as_bytes() == name.as_bytes()))
        .map(|(key, value)| {
            let mut entry = key.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            c_string(entry)
        })
        .collect();
    for (name, value) in restored {
        if let Some(value) = value {
            let mut entry = name.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            env.push(c_string(entry));
        }
    }
    let invocation = Invocation {
        program: c_string(program),
        argv: argv.into_iter().map(c_string).collect(),
        env,
    };
    match prepare(&invocation, takeover_socket.as_deref(), &log) {
        Ok(prepared) => interpose(invocation, prepared, signals, log),
        Err(InPlace(reason)) => {
            log.event("relay", "in_place", &reason);
            exec_in_place(&invocation, &signals)
        }
    }
}

/// `bytes` as a C string; an interior NUL (which no `execve` argument can
/// hold) truncates it there.
fn c_string(mut bytes: Vec<u8>) -> CString {
    if let Some(nul) = bytes.iter().position(|byte| *byte == 0) {
        bytes.truncate(nul);
    }
    CString::new(bytes).unwrap_or_default()
}

/// Decide whether the command can be interposed on, and connect to the
/// recorder if so.
///
/// # Errors
///
/// [`InPlace`] with the reason it cannot.
pub fn prepare(
    invocation: &Invocation,
    takeover_socket: Option<&std::ffi::OsStr>,
    log: &Log,
) -> Result<Prepared, InPlace> {
    let socket = takeover_socket
        .filter(|socket| !socket.is_empty())
        .ok_or_else(|| InPlace("no takeover socket".into()))?;
    let stdio = classify_standard();
    check_claude_code_bash_tool(&invocation.env, &stdio)?;
    check_terminals(&stdio)?;
    check_no_inherited_duplicates(&stdio)?;
    let controlling_terminal = wants_controlling_terminal(&invocation.env, &stdio);
    let recorder = hello(std::path::Path::new(socket)).map_err(|error| {
        InPlace(format!(
            "the recorder's takeover socket did not accept the command: {error}"
        ))
    })?;
    log.event(
        "relay",
        "interpose",
        &format!(
            "stdin {:?}, stdout {:?}, stderr {:?}, controlling terminal {controlling_terminal}",
            stdio[0].kind, stdio[1].kind, stdio[2].kind
        ),
    );
    Ok(Prepared {
        stdio,
        recorder,
        controlling_terminal,
    })
}

/// A Claude Code tool shell (`AI_AGENT=claude-code_<version>_agent`) is taken
/// over only in its Bash tool's shape: standard output to the task's output
/// file. Its `Monitor` tool runs a command the same way but reads its output
/// through pipes as it is written (`onStdout`; 2.1.272 / 2.1.300 bundles):
/// such a command is watched, not waited on, so it is never taken over.
fn check_claude_code_bash_tool(env: &[CString], stdio: &[StdioEntry; 3]) -> Result<(), InPlace> {
    if is_claude_code_tool_shell(env) && stdio[1].kind != StdioKind::File {
        return Err(InPlace(
            "a Claude Code command whose output is not its Bash tool's output file (the \
             Monitor tool reads such a command's output as it is written)"
                .into(),
        ));
    }
    Ok(())
}

/// Whether `env` carries Claude Code's tool-shell tag
/// (`AI_AGENT=claude-code_<version>_agent`).
fn is_claude_code_tool_shell(env: &[CString]) -> bool {
    env.iter().any(|entry| {
        entry
            .as_bytes()
            .strip_prefix(b"AI_AGENT=claude-code_")
            .is_some_and(|tag| tag.ends_with(b"_agent"))
    })
}

/// Whether the keeper gives the command a controlling terminal of its own
/// (`specs/Agent-Anti-Halting.md` AAH-AREQ9): a Claude Code command none of
/// whose standard streams is a terminal. [`check_terminals`] has already
/// refused to interpose on a command whose session has a controlling
/// terminal, so such a command has no `/dev/tty` at all without it. Other
/// harnesses' commands are left as they are: the requirement names Claude
/// Code.
fn wants_controlling_terminal(env: &[CString], stdio: &[StdioEntry; 3]) -> bool {
    is_claude_code_tool_shell(env) && !stdio.iter().any(|entry| entry.kind == StdioKind::Terminal)
}

/// A terminal is relayed only when it is **this command's own**: the relay's
/// controlling terminal, of a session the relay leads (the shape node-pty and
/// Codex give a command run on a pseudo-terminal), carrying every relayed
/// standard stream. The keeper puts it in raw mode while it relays, which
/// must never happen to a terminal another process uses. And a command whose
/// session has a controlling terminal it does not use for its standard
/// streams (Goose run in a terminal starts its commands in its own session)
/// could no longer open `/dev/tty` from a session of its own.
fn check_terminals(stdio: &[StdioEntry; 3]) -> Result<(), InPlace> {
    // SAFETY: getpid/getsid have no preconditions.
    let (pid, session) = unsafe { (libc::getpid(), libc::getsid(0)) };
    let terminals: Vec<&StdioEntry> =
        stdio.iter().filter(|entry| entry.kind == StdioKind::Terminal).collect();
    if !terminals.is_empty() {
        for terminal in &terminals {
            // SAFETY: tcgetsid on an open descriptor.
            let owner = unsafe { libc::tcgetsid(terminal.fd) };
            if owner != pid || session != pid {
                return Err(InPlace(format!(
                    "standard stream {} is a terminal the command does not own (its session \
                     leader is {owner}, the relay is {pid})",
                    terminal.fd
                )));
            }
        }
        if stdio
            .iter()
            .any(|entry| entry.kind.relayed() && entry.kind != StdioKind::Terminal)
        {
            return Err(InPlace(
                "the command's standard streams mix a terminal with pipes or files".into(),
            ));
        }
        return Ok(());
    }
    // No terminal among the standard streams: the session must have none
    // either, or the command would lose `/dev/tty`.
    // SAFETY: opening /dev/tty without making it a controlling terminal.
    let tty = unsafe {
        libc::open(
            c"/dev/tty".as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if tty >= 0 {
        // SAFETY: closing the descriptor just opened.
        unsafe { libc::close(tty) };
        return Err(InPlace(
            "the command's session has a controlling terminal it does not use for its standard \
             streams"
                .into(),
        ));
    }
    Ok(())
}

/// A descriptor beyond 2 that is another copy of a relayed standard stream
/// (a pipe or socket the harness waits on) would keep the agent's call
/// waiting after a takeover, since the command keeps it.
fn check_no_inherited_duplicates(stdio: &[StdioEntry; 3]) -> Result<(), InPlace> {
    let relayed: Vec<&StdioEntry> = stdio
        .iter()
        .filter(|entry| {
            matches!(
                entry.kind,
                StdioKind::Fifo | StdioKind::Socket | StdioKind::Terminal
            )
        })
        .collect();
    if relayed.is_empty() {
        return Ok(());
    }
    for fd in open_descriptors().into_iter().filter(|fd| *fd > 2) {
        let other = crate::stdio::classify(fd);
        if relayed.iter().any(|entry| entry.same_object(&other)) {
            // SAFETY: F_GETFD only queries.
            let cloexec = unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC != 0;
            if !cloexec {
                return Err(InPlace(format!(
                    "descriptor {fd} is another copy of a standard stream, which the command \
                     would keep after a takeover"
                )));
            }
        }
    }
    Ok(())
}

/// Connect to the recorder's takeover socket and ask whether it takes
/// commands over; the connection, past an accepting answer.
///
/// # Errors
///
/// A connection or protocol failure, or a refusal.
pub fn hello(socket: &std::path::Path) -> io::Result<OwnedFd> {
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    let fd: OwnedFd = stream.into();
    crate::protocol::set_cloexec(fd.as_raw_fd());
    crate::protocol::no_sigpipe(fd.as_raw_fd());
    let message = KeeperMessage::Hello {
        version: PROTOCOL_VERSION,
        // SAFETY: getpid has no preconditions.
        relay_pid: unsafe { libc::getpid() } as u32,
    };
    send(fd.as_raw_fd(), &message, &[]).map_err(io::Error::other)?;
    let mut reader = FrameReader::new();
    match reader.recv::<RecorderMessage>(fd.as_raw_fd(), HELLO_TIMEOUT) {
        Ok(RecorderMessage::HelloAck { accepted: true }) => Ok(fd),
        Ok(RecorderMessage::HelloAck { accepted: false }) => {
            Err(io::Error::other("the recorder does not take commands over"))
        }
        Ok(other) => Err(io::Error::other(format!("unexpected answer {other:?}"))),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// Run the command in this process (no interposition), with the signal state
/// the agent gave it. Exits like a shell that could not execute it when
/// `execve` fails.
///
/// Restoring `signals` is not optional: `execve` keeps the **ignored**
/// dispositions and the mask, so without it the command would inherit the
/// Rust runtime's `SIGPIPE = SIG_IGN` and a pipeline like `… | head` would
/// never see its writer die. A command run in place must be the command the
/// agent would have run.
pub fn exec_in_place(invocation: &Invocation, signals: &SignalState) -> ! {
    let argv = pointers(&invocation.argv);
    // The command carries a marker that it runs in the relay's place, which is
    // how the activity record counts it as a tool execution once its argv no
    // longer names the relay (`IN_PLACE_ENV`).
    // First, so a long environment cannot push it past what a reader of
    // `/proc/<pid>/environ` takes.
    let mut marked = vec![c_string(
        format!("{}=1", ah_command_trace_proto::command_relay::IN_PLACE_ENV).into_bytes(),
    )];
    marked.extend(invocation.env.iter().cloned());
    let env = pointers(&marked);
    // SAFETY: this process is about to be replaced by the command, so setting
    // the dispositions and mask it must start with is exactly what a forked
    // child does before `exec`.
    unsafe { signals.restore() };
    // SAFETY: NUL-terminated pointer arrays over live CStrings.
    unsafe { libc::execve(invocation.program.as_ptr(), argv.as_ptr(), env.as_ptr()) };
    exec_failed(&invocation.program)
}

/// The NULL-terminated pointer array of `strings`.
pub(crate) fn pointers(strings: &[CString]) -> Vec<*const libc::c_char> {
    strings
        .iter()
        .map(|string| string.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect()
}

/// Report a failed `execve` the way a shell does (`<program>: <error>` on
/// standard error) and exit 127 (not found) or 126. Async-signal-safe: the
/// message is assembled in a stack buffer.
pub(crate) fn exec_failed(program: &CString) -> ! {
    // SAFETY: errno read, then only write(2) and _exit(2).
    unsafe {
        let errno = *errno_location();
        let mut message = [0u8; 512];
        let mut len = 0;
        for part in [
            b"ah-command-relay: cannot execute ".as_slice(),
            program.as_bytes(),
            b"\n".as_slice(),
        ] {
            let take = part.len().min(message.len() - len);
            message[len..len + take].copy_from_slice(&part[..take]);
            len += take;
        }
        libc::write(2, message.as_ptr().cast(), len);
        libc::_exit(if errno == libc::ENOENT { 127 } else { 126 })
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__errno_location()
}
#[cfg(not(any(target_os = "linux", target_os = "android")))]
unsafe fn errno_location() -> *mut libc::c_int {
    libc::__error()
}

/// Fork the keeper and wait as the command's stand-in.
fn interpose(invocation: Invocation, prepared: Prepared, signals: SignalState, log: Log) -> ! {
    let (relay_end, keeper_end) = match crate::protocol::socket_pair() {
        Ok(pair) => pair,
        Err(error) => {
            log.event("relay", "in_place", &format!("no relay channel: {error}"));
            exec_in_place(&invocation, &signals)
        }
    };
    // The forwarded signals stay blocked across the fork until each side
    // routes them to its own loop.
    let blocked = block(&FORWARDED);
    // SAFETY: fork in a single-threaded process.
    let keeper = unsafe { libc::fork() };
    if keeper < 0 {
        unblock(&blocked);
        log.event(
            "relay",
            "in_place",
            &format!("fork failed: {}", io::Error::last_os_error()),
        );
        drop((relay_end, keeper_end, prepared));
        exec_in_place(&invocation, &signals)
    }
    if keeper == 0 {
        drop(relay_end);
        crate::keeper::run(crate::keeper::KeeperSetup {
            relay: keeper_end,
            recorder: Some(prepared.recorder),
            stdio: prepared.stdio,
            controlling_terminal: prepared.controlling_terminal,
            invocation,
            signals,
            log,
        })
    }
    drop(keeper_end);
    drop(prepared.recorder);
    let pipe = match SignalPipe::install(&FORWARDED) {
        Ok(pipe) => Some(pipe),
        Err(error) => {
            log.event(
                "relay",
                "signals",
                &format!("cannot route signals: {error}"),
            );
            None
        }
    };
    unblock(&blocked);
    wait_as_the_command(relay_end, keeper as u32, pipe, &log)
}

/// Block `signals`, returning them for [`unblock`].
fn block(signals: &[libc::c_int]) -> libc::sigset_t {
    // SAFETY: building and applying a signal set.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &signal in signals {
            libc::sigaddset(&mut set, signal);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

/// Unblock what [`block`] blocked.
fn unblock(set: &libc::sigset_t) {
    // SAFETY: applying a signal set built by `block`.
    unsafe { libc::sigprocmask(libc::SIG_UNBLOCK, set, std::ptr::null_mut()) };
}

/// The relay's loop: forward signals to the command's group; end as the
/// keeper says (mirroring the command's exit, or releasing the agent's call
/// with the block).
fn wait_as_the_command(
    keeper_channel: OwnedFd,
    keeper: u32,
    signals: Option<SignalPipe>,
    log: &Log,
) -> ! {
    let channel = keeper_channel.as_raw_fd();
    let mut reader = FrameReader::new();
    let mut command: Option<u32> = None;
    let mut pending: Vec<libc::c_int> = Vec::new();
    loop {
        let mut fds = vec![libc::pollfd {
            fd: channel,
            events: libc::POLLIN,
            revents: 0,
        }];
        if let Some(pipe) = &signals {
            fds.push(libc::pollfd {
                fd: pipe.fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        // SAFETY: polling a live array of pollfds.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if ready < 0 {
            continue; // EINTR: a signal arrived; drained below.
        }
        if let Some(pipe) = &signals {
            for signal in pipe.drain() {
                match command {
                    Some(pid) => forward(signal, pid, log),
                    None => pending.push(signal),
                }
            }
        }
        if fds[0].revents == 0 {
            continue;
        }
        match reader.fill(channel) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(_) => keeper_gone(keeper, command, log),
        }
        loop {
            match reader.next_message::<ToRelay>() {
                Ok(Some(ToRelay::Started { command_pid })) => {
                    command = Some(command_pid);
                    for signal in pending.drain(..) {
                        forward(signal, command_pid, log);
                    }
                }
                Ok(Some(ToRelay::Exited { wait_status })) => {
                    log.event("relay", "mirror", &format!("wait status {wait_status:#x}"));
                    exit_like(wait_status)
                }
                Ok(Some(ToRelay::Release {
                    block,
                    newline_first,
                    exit_code,
                })) => release(channel, &block, newline_first, exit_code, log),
                Ok(None) => break,
                Err(_) => keeper_gone(keeper, command, log),
            }
        }
        if reader.is_closed() {
            keeper_gone(keeper, command, log);
        }
    }
}

/// Pass `signal` on to the command's process group.
fn forward(signal: libc::c_int, command: u32, log: &Log) {
    // SAFETY: kill(2) on the command's process group (its pid: it leads it).
    if unsafe { libc::kill(-(command as libc::pid_t), signal) } != 0 {
        log.event(
            "relay",
            "forward",
            &format!("signal {signal}: {}", io::Error::last_os_error()),
        );
    }
}

/// The keeper ended without saying how the command did: it crashed, or was
/// killed alone. The command cannot outlive the call it belongs to.
fn keeper_gone(keeper: u32, command: Option<u32>, log: &Log) -> ! {
    log.event("relay", "keeper_gone", &format!("command {command:?}"));
    if let Some(command) = command {
        // SAFETY: kill(2) on the command's process group.
        unsafe { libc::kill(-(command as libc::pid_t), libc::SIGKILL) };
    }
    let mut status = 0;
    // SAFETY: reaping the keeper, our child.
    unsafe { libc::waitpid(keeper as libc::pid_t, &mut status, 0) };
    let message = b"ah-command-relay: the command's keeper ended unexpectedly\n";
    // SAFETY: writing a static message to standard error, then exiting.
    unsafe {
        libc::write(2, message.as_ptr().cast(), message.len());
        libc::_exit(1)
    }
}

/// The command was taken over: write the block where its output went, tell
/// the keeper, and exit normally with `exit_code` (no signal may interrupt
/// it now).
fn release(channel: RawFd, block: &str, newline_first: bool, exit_code: i32, log: &Log) -> ! {
    // SAFETY: blocking every signal for the last few steps.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_BLOCK, &all, std::ptr::null_mut());
    }
    let mut text = Vec::with_capacity(block.len() + 1);
    if newline_first {
        text.push(b'\n');
    }
    text.extend_from_slice(block.as_bytes());
    let written = write_bounded(1, &text, Instant::now() + RELEASE_WRITE_TIMEOUT);
    log.event(
        "relay",
        "released",
        &format!(
            "block written: {written} of {} bytes; exit {exit_code}",
            text.len()
        ),
    );
    let _ = send(channel, &ToKeeper::Released, &[]);
    // SAFETY: _exit has no preconditions.
    unsafe { libc::_exit(exit_code) }
}

/// Write `data` to `fd`, waiting for it to be writable, until `deadline`.
/// Returns how much was written.
fn write_bounded(fd: RawFd, data: &[u8], deadline: Instant) -> usize {
    let mut written = 0;
    while written < data.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let ready =
            unsafe { libc::poll(&mut pollfd, 1, left.as_millis().min(1000) as libc::c_int) };
        if ready <= 0 {
            continue;
        }
        if pollfd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
            break;
        }
        // At most PIPE_BUF bytes per write: a pipe reported writable takes
        // that many without blocking.
        let chunk = (data.len() - written).min(libc::PIPE_BUF);
        // SAFETY: writing a slice of a live buffer.
        let n = unsafe { libc::write(fd, data[written..].as_ptr().cast(), chunk) };
        if n > 0 {
            written += n as usize;
        } else if n < 0
            && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            && io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock
        {
            break;
        }
    }
    written
}
