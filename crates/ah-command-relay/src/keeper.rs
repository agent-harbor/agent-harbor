// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The keeper: the command's parent, owner of its I/O, and the side of the
//! interposition the recorder talks to.
//!
//! Forked by the [relay](crate::relay), the keeper starts the command in a
//! **session of its own** (so no group signal, hang-up or `killpg` aimed at
//! the relay's group reaches it except through the relay) on descriptors it
//! made ([`crate::stdio`]: a pseudo-terminal where the agent gave a terminal,
//! pipes or socket pairs elsewhere), and relays between them and the agent's:
//!
//! ```text
//! agent ─ fds 0/1/2 ─► relay (agent's child, waits)          keeper's
//!                       └─ keeper (relay's group) ─ own fds ─► command (own session)
//! ```
//!
//! With a [session holder](crate::session_holder) (a command with a
//! controlling terminal) the command's session is the holder's, and its
//! process group is still its own.
//!
//! It stays in the **relay's process group** — the harness's — as its
//! sentinel: a signal the harness sends that group after the relay has exited
//! (Codex `SIGKILL`s it after every call; opencode `SIGTERM`s it after a
//! non-zero exit; a terminal hang-up) is passed on to what is left of the
//! command's group, exactly as it would have reached the command's leftovers
//! in the harness's group. A `SIGKILL` it cannot catch ends its connection to
//! the recorder, which then kills the command's group itself
//! ([`crate::server`]). If the relay dies without the keeper having told it how
//! the command ended (a `SIGKILL` to the relay alone — Goose's timeout), the
//! command's group is killed too: the command never outlives the call it
//! belongs to unless it was taken over.
//!
//! When the command exits, its output so far is written to the agent first,
//! then the relay is told the wait status to exit with; output its leftovers
//! write later is relayed until they close it, and the agent's descriptors
//! are closed only then — the agent sees the exit when the command exits and
//! end-of-file when the last writer goes, as without the relay.
//!
//! **A takeover** is two-phase ([`crate::protocol`]): on `Detach` the keeper
//! stops relaying, writes out what it already read, and hands the recorder
//! duplicates of the command's I/O; nothing has reached the agent, and an
//! `Abort` (or no answer) resumes relaying. On `Commit` it restores the
//! agent's terminal, leaves the harness's session (`setsid`), closes every
//! copy of the agent's descriptors and its own copies of the command's, tells
//! the relay to write the block and exit, and stays the command's parent
//! only to report its exit to the recorder — or, if the recorder goes away
//! first, to terminate it.
//!
//! **A Claude Code command** (none of whose standard streams is a terminal)
//! also gets a pseudo-terminal of the keeper's as its **controlling terminal
//! only** (`specs/Agent-Anti-Halting.md` AAH-AREQ9), so a prompt on
//! `/dev/tty` waits there instead of failing. Its session is led by a
//! [session holder](crate::session_holder) between the keeper and the
//! command, so the command's exit hangs up none of its leftovers. The keeper
//! reads the terminal into its tail (never into the agent's output) and
//! hands it over first at a takeover.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use crate::log::Log;
use crate::protocol::{
    DetachedIo, FrameReader, KeeperMessage, OUTPUT_TAIL_BYTES, RecorderMessage, ToKeeper, ToRelay,
    send,
};
use crate::relay::{Invocation, exec_failed, pointers};
use crate::session_holder::Holder;
use crate::signals::{FORWARDED, SignalPipe, SignalState};
use crate::stdio::{StdioEntry, StdioKind, dup_untraced, pipe, set_nonblocking};

/// The lowest descriptor number the keeper's own descriptors take, so they
/// never land on a number the command inherits from the agent.
const HIGH_FD: RawFd = 10;

/// How much the keeper buffers per direction before it stops reading.
const BUFFER_LIMIT: usize = 256 * 1024;

/// How long the keeper waits for the agent to take the command's output
/// before it gives up on it (at the command's exit and at a takeover).
const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a `Detach` may wait for its `Commit` / `Abort`.
const DETACH_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a committing keeper waits for the relay to write the block.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(8);

/// How long a terminal's last output may take to reach its master after the
/// command exits.
const TERMINAL_SETTLE: Duration = Duration::from_millis(10);

/// How often a keeper with nothing left to relay checks whether the
/// command's process group is empty.
const GROUP_POLL: Duration = Duration::from_millis(250);

/// Grace between `SIGTERM` and `SIGKILL` when a kept command is terminated
/// because the recorder went away.
const TERMINATE_GRACE: Duration = Duration::from_secs(1);

/// What the relay hands its forked keeper.
pub struct KeeperSetup {
    /// The channel to the relay.
    pub relay: OwnedFd,
    /// The connection to the recorder's takeover socket.
    pub recorder: Option<OwnedFd>,
    /// The relay's standard descriptors, classified.
    pub stdio: [StdioEntry; 3],
    /// Whether the command gets a controlling terminal of the keeper's
    /// ([`crate::relay::Prepared::controlling_terminal`]).
    pub controlling_terminal: bool,
    /// The command.
    pub invocation: Invocation,
    /// The signal state the command starts with.
    pub signals: SignalState,
    /// Diagnostics.
    pub log: Log,
}

/// The keeper's `main`: never returns.
pub fn run(setup: KeeperSetup) -> ! {
    let log = setup.log.clone();
    match Keeper::start(setup) {
        Ok(keeper) => keeper.run(),
        Err((relay, error)) => {
            log.event("keeper", "start_failed", &error.to_string());
            // The relay exits as a shell that could not run the command.
            let _ = send(
                relay.as_raw_fd(),
                &ToRelay::Exited {
                    wait_status: 127 << 8,
                },
                &[],
            );
            // SAFETY: _exit has no preconditions.
            unsafe { libc::_exit(0) }
        }
    }
}

/// Where a relayed byte stream goes, and how the keeper may write there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sink {
    /// One of the keeper's own non-blocking descriptors.
    Own,
    /// The agent's pipe or terminal: written only when `poll` says it is
    /// writable, at most `PIPE_BUF` bytes at a time, which never blocks
    /// (the descriptor shares its open file description with processes the
    /// keeper does not own, so it is never made non-blocking).
    AgentPipe,
    /// The agent's socket: `send(MSG_DONTWAIT)`.
    AgentSocket,
    /// The agent's regular file (or device): a write never blocks.
    AgentFile,
}

/// One relayed direction.
#[derive(Debug)]
struct Pump {
    /// What it is, for diagnostics.
    name: &'static str,
    /// Where bytes come from.
    from: RawFd,
    /// Whether `from` is the agent's (never non-blocking; read on `POLLIN`).
    from_agent: bool,
    /// Where they go.
    to: RawFd,
    sink: Sink,
    /// Read but not yet written.
    buffer: Vec<u8>,
    /// `from` reached end-of-file (or failed).
    eof: bool,
    /// `to` is gone: what arrives is dropped.
    sink_gone: bool,
    /// Whether this pump carries the agent's standard output (the block goes
    /// after it).
    stdout: bool,
}

impl Pump {
    fn done(&self) -> bool {
        self.eof && (self.buffer.is_empty() || self.sink_gone)
    }
}

/// Where the keeper is in the command's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The command runs; the keeper relays.
    Relaying,
    /// A `Detach` handed the command's I/O to the recorder; relaying is
    /// paused until `Commit` or `Abort`.
    Detaching { since: Instant },
    /// The command exited; the keeper relays what its leftovers write.
    Draining,
    /// Nothing left to relay; waiting for the command's group to empty.
    Lingering,
    /// Taken over: only the command's exit and the recorder matter.
    Kept,
}

/// The keeper's state.
struct Keeper {
    log: Log,
    relay: Option<OwnedFd>,
    relay_reader: FrameReader,
    /// Whether the relay was told how the command ended (or to release).
    relay_told: bool,
    recorder: Option<OwnedFd>,
    recorder_reader: FrameReader,
    signals: SignalPipe,
    command: libc::pid_t,
    status: Option<libc::c_int>,
    phase: Phase,
    pumps: Vec<Pump>,
    /// Every descriptor the keeper holds that is the agent's (closed at the
    /// end of relaying or at a commit).
    agent_fds: Vec<OwnedFd>,
    /// The keeper's own ends of the command's I/O.
    own_fds: Vec<OwnedFd>,
    /// The command's terminal, when it runs on one.
    terminal: Option<Terminal>,
    /// The command's standard input as the keeper writes it (a raw fd into
    /// `own_fds`), when relayed through a pipe or socket.
    command_stdin: Option<RawFd>,
    /// The read ends of the command's relayed outputs (raw fds into
    /// `own_fds`), standard output first.
    command_outputs: Vec<RawFd>,
    /// The last bytes written to the agent's standard output, and, for a
    /// command with a controlling terminal, what it wrote to that terminal,
    /// in the order the keeper read them, as terminal output (the pipes'
    /// newlines written as a terminal writes them).
    tail: Vec<u8>,
    /// The last byte added to `tail` (for the newline translation).
    tail_last: u8,
    /// The last byte written to the agent's standard output (whether the
    /// block needs a newline before it).
    agent_last: Option<u8>,
    /// The command's controlling terminal, when the keeper gave it one.
    controlling: Option<ControllingTerminal>,
    /// The command's session holder, when it has a controlling terminal.
    holder: Option<Holder>,
    /// What the holder's status pipe delivered past the command's pid.
    holder_status: Vec<u8>,
}

/// The pseudo-terminal that is a command's controlling terminal only.
struct ControllingTerminal {
    /// The master (in `own_fds`).
    master: RawFd,
    /// The keeper's slave, until the holder (which keeps its own) runs.
    slave: Option<OwnedFd>,
    /// Whether the master still delivers (not yet end-of-file or `EIO`).
    open: bool,
}

/// The command's pseudo-terminal and the agent's terminal it stands for.
struct Terminal {
    /// The master (in `own_fds`).
    master: RawFd,
    /// The keeper's copy of the slave: kept open until the command exits so
    /// its last output can still be read from the master.
    slave: Option<OwnedFd>,
    /// The agent's terminal (in `agent_fds`).
    outer: RawFd,
    /// The agent's terminal's settings before it was made raw.
    saved: libc::termios,
}

impl Keeper {
    /// Set the command's I/O up and start it.
    fn start(setup: KeeperSetup) -> Result<Self, (OwnedFd, io::Error)> {
        let KeeperSetup {
            relay,
            recorder,
            stdio,
            controlling_terminal,
            invocation,
            signals: command_signals,
            log,
        } = setup;
        let mut handled: Vec<libc::c_int> = FORWARDED.to_vec();
        handled.extend([libc::SIGCHLD, libc::SIGWINCH]);
        let signal_pipe = match SignalPipe::install(&handled) {
            Ok(pipe) => pipe,
            Err(error) => return Err((relay, error)),
        };
        let mut keeper = Self {
            log,
            relay: None,
            relay_reader: FrameReader::new(),
            relay_told: false,
            recorder,
            recorder_reader: FrameReader::new(),
            signals: signal_pipe,
            command: 0,
            status: None,
            phase: Phase::Relaying,
            pumps: Vec::new(),
            agent_fds: Vec::new(),
            own_fds: Vec::new(),
            terminal: None,
            command_stdin: None,
            command_outputs: Vec::new(),
            tail: Vec::new(),
            tail_last: 0,
            agent_last: None,
            controlling: None,
            holder: None,
            holder_status: Vec::new(),
        };
        let plan = match keeper.plan(&stdio, controlling_terminal) {
            Ok(plan) => plan,
            Err(error) => return Err((relay, error)),
        };
        match keeper.spawn(&invocation, &command_signals, &plan) {
            Ok(pid) => keeper.command = pid,
            Err(error) => return Err((relay, error)),
        }
        drop(plan);
        keeper.relay = Some(relay);
        keeper.started();
        Ok(keeper)
    }

    /// Make the command's descriptors and the pumps; the descriptor each of
    /// the command's 0/1/2 gets (`None`: closed).
    fn plan(&mut self, stdio: &[StdioEntry; 3], controlling: bool) -> io::Result<CommandFds> {
        // The agent's descriptors, duplicated out of the shim's sight and away
        // from 0/1/2, which then hold /dev/null so no copy of the agent's
        // descriptors stays at a number the keeper does not track.
        let mut agent: [Option<RawFd>; 3] = [None; 3];
        for entry in stdio {
            if entry.kind == StdioKind::Closed {
                continue;
            }
            let dup = dup_untraced(entry.fd, HIGH_FD)?;
            agent[entry.fd as usize] = Some(dup.as_raw_fd());
            self.agent_fds.push(dup);
        }
        let null = std::fs::OpenOptions::new().read(true).write(true).open("/dev/null")?;
        for fd in 0..3 {
            // SAFETY: dup2 of an owned /dev/null onto a standard descriptor.
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
        drop(null);

        let mut command = CommandFds::default();
        if stdio.iter().any(|entry| entry.kind == StdioKind::Terminal) {
            self.plan_terminal(stdio, &agent, &mut command)?;
        } else {
            self.plan_streams(stdio, &agent, &mut command)?;
            if controlling {
                let (master, slave) = crate::session_holder::controlling_pty()?;
                self.controlling = Some(ControllingTerminal {
                    master: master.as_raw_fd(),
                    slave: Some(slave),
                    open: true,
                });
                self.own_fds.push(master);
            }
        }
        // Devices are handed through as they are.
        for entry in stdio.iter().filter(|entry| entry.kind == StdioKind::Device) {
            command.fds[entry.fd as usize] = agent[entry.fd as usize];
        }
        Ok(command)
    }

    /// The command runs on a pseudo-terminal of its own, a copy of the
    /// agent's (settings, size); the agent's terminal is made raw so its line
    /// discipline passes every byte through to the command's, which then
    /// does the echoing, the signal keys and the line editing as the agent's
    /// would have.
    fn plan_terminal(
        &mut self,
        stdio: &[StdioEntry; 3],
        agent: &[Option<RawFd>; 3],
        command: &mut CommandFds,
    ) -> io::Result<()> {
        let outer = stdio
            .iter()
            .rev()
            .find(|entry| entry.kind == StdioKind::Terminal)
            .and_then(|entry| agent[entry.fd as usize])
            .ok_or_else(|| io::Error::other("no terminal descriptor"))?;
        let (master, slave) = open_pty()?;
        // SAFETY: termios/winsize queries and settings on open terminals.
        let saved = unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(outer, &mut saved) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &saved);
            let mut size: libc::winsize = std::mem::zeroed();
            if libc::ioctl(outer, libc::TIOCGWINSZ, &mut size) == 0 {
                libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size);
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(outer, libc::TCSANOW, &raw);
            saved
        };
        set_nonblocking(master.as_raw_fd())?;
        let master_fd = master.as_raw_fd();
        for entry in stdio.iter().filter(|entry| entry.kind == StdioKind::Terminal) {
            command.fds[entry.fd as usize] = Some(slave.as_raw_fd());
        }
        // Input reaches the command through its terminal's master; what the
        // terminal prints goes back to the agent's.
        self.pumps.push(Pump {
            name: "terminal input",
            from: outer,
            from_agent: true,
            to: master_fd,
            sink: Sink::Own,
            buffer: Vec::new(),
            eof: false,
            sink_gone: false,
            stdout: false,
        });
        self.pumps.push(Pump {
            name: "terminal output",
            from: master_fd,
            from_agent: false,
            to: outer,
            sink: Sink::AgentPipe,
            buffer: Vec::new(),
            eof: false,
            sink_gone: false,
            stdout: true,
        });
        self.own_fds.push(master);
        self.terminal = Some(Terminal {
            master: master_fd,
            slave: Some(slave),
            outer,
            saved,
        });
        Ok(())
    }

    /// Pipes or socket pairs for every relayed standard stream (one for
    /// standard output and standard error when they are the same object).
    fn plan_streams(
        &mut self,
        stdio: &[StdioEntry; 3],
        agent: &[Option<RawFd>; 3],
        command: &mut CommandFds,
    ) -> io::Result<()> {
        let sink_of = |kind: StdioKind| match kind {
            StdioKind::Socket => Sink::AgentSocket,
            StdioKind::File | StdioKind::Device => Sink::AgentFile,
            _ => Sink::AgentPipe,
        };
        // Standard input: the keeper writes, the command reads.
        let input = &stdio[0];
        if input.kind.relayed() {
            let (command_end, keeper_end) = channel(input.kind)?;
            set_nonblocking(keeper_end.as_raw_fd())?;
            command.fds[0] = Some(command_end.as_raw_fd());
            self.command_stdin = Some(keeper_end.as_raw_fd());
            self.pumps.push(Pump {
                name: "stdin",
                from: agent[0].ok_or_else(|| io::Error::other("stdin"))?,
                from_agent: true,
                to: keeper_end.as_raw_fd(),
                sink: Sink::Own,
                buffer: Vec::new(),
                eof: false,
                sink_gone: false,
                stdout: false,
            });
            command.held.push(command_end);
            self.own_fds.push(keeper_end);
        }
        // Standard output and error: the command writes, the keeper reads.
        let merged = stdio[1].kind.relayed() && stdio[1].same_object(&stdio[2]);
        for entry in [&stdio[1], &stdio[2]] {
            if !entry.kind.relayed() {
                continue;
            }
            if merged && entry.fd == 2 {
                command.fds[2] = command.fds[1];
                continue;
            }
            let (keeper_end, command_end) = channel(entry.kind)?;
            set_nonblocking(keeper_end.as_raw_fd())?;
            command.fds[entry.fd as usize] = Some(command_end.as_raw_fd());
            self.command_outputs.push(keeper_end.as_raw_fd());
            self.pumps.push(Pump {
                name: if entry.fd == 1 { "stdout" } else { "stderr" },
                from: keeper_end.as_raw_fd(),
                from_agent: false,
                to: agent[entry.fd as usize].ok_or_else(|| io::Error::other("output"))?,
                sink: sink_of(entry.kind),
                buffer: Vec::new(),
                eof: false,
                sink_gone: false,
                stdout: entry.fd == 1,
            });
            command.held.push(command_end);
            self.own_fds.push(keeper_end);
        }
        Ok(())
    }

    /// Fork and execute the command in a session of its own.
    fn spawn(
        &mut self,
        invocation: &Invocation,
        signals: &SignalState,
        plan: &CommandFds,
    ) -> io::Result<libc::pid_t> {
        // Everything the child needs, prepared before the fork: the child
        // only makes async-signal-safe calls.
        let argv = pointers(&invocation.argv);
        let env = pointers(&invocation.env);
        let program: &CString = &invocation.program;
        let slave = self
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.slave.as_ref().map(AsRawFd::as_raw_fd));
        let targets = plan.fds;
        if let Some(slave) =
            self.controlling.as_mut().and_then(|controlling| controlling.slave.take())
        {
            // A session holder leads the command's session and owns its
            // controlling terminal (`crate::session_holder`); the keeper
            // keeps no copy of the slave.
            let holder =
                crate::session_holder::spawn(slave.as_raw_fd(), targets, invocation, signals)?;
            let command = holder.command;
            self.holder = Some(holder);
            return Ok(command);
        }
        // SAFETY: fork in a single-threaded process; the child below only
        // calls async-signal-safe functions before execve/_exit.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            // SAFETY: async-signal-safe calls only, in the forked child.
            unsafe {
                libc::setsid();
                if let Some(slave) = slave {
                    libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
                }
                for (target, source) in targets.iter().enumerate() {
                    match source {
                        Some(source) => {
                            libc::dup2(*source, target as RawFd);
                        }
                        None => {
                            libc::close(target as RawFd);
                        }
                    }
                }
                signals.restore();
                libc::execve(program.as_ptr(), argv.as_ptr(), env.as_ptr());
            }
            exec_failed(program)
        }
        Ok(pid)
    }

    /// Tell the relay and the recorder the command runs.
    fn started(&mut self) {
        let pid = self.command as u32;
        if let Some(relay) = &self.relay {
            let _ = send(
                relay.as_raw_fd(),
                &ToRelay::Started { command_pid: pid },
                &[],
            );
        }
        let message = KeeperMessage::Started {
            // SAFETY: getpid has no preconditions.
            keeper_pid: unsafe { libc::getpid() } as u32,
            command_pid: pid,
            terminal: self.terminal.is_some(),
            session_holder: self.holder.as_ref().map(|holder| holder.pid as u32),
        };
        self.send_recorder(&message, &[]);
        self.log.event("keeper", "started", &format!("command {pid}"));
    }

    /// Send to the recorder; a failure ends the connection (no takeover is
    /// possible any more, which changes nothing for the command).
    fn send_recorder(&mut self, message: &KeeperMessage, fds: &[RawFd]) -> bool {
        let Some(recorder) = &self.recorder else {
            return false;
        };
        match send(recorder.as_raw_fd(), message, fds) {
            Ok(()) => true,
            Err(error) => {
                self.log.event("keeper", "recorder_gone", &error.to_string());
                self.recorder = None;
                false
            }
        }
    }

    /// The keeper's loop.
    fn run(mut self) -> ! {
        loop {
            self.turn();
        }
    }

    /// One `poll` and everything it reports.
    fn turn(&mut self) {
        let relaying = matches!(self.phase, Phase::Relaying | Phase::Draining);
        let mut fds: Vec<libc::pollfd> = Vec::new();
        let mut roles: Vec<Role> = Vec::new();
        let mut watch =
            |fds: &mut Vec<libc::pollfd>, fd: RawFd, events: libc::c_short, role: Role| {
                fds.push(libc::pollfd {
                    fd,
                    events,
                    revents: 0,
                });
                roles.push(role);
            };
        watch(&mut fds, self.signals.fd(), libc::POLLIN, Role::Signals);
        if let Some(relay) = &self.relay {
            watch(&mut fds, relay.as_raw_fd(), libc::POLLIN, Role::Relay);
        }
        if let Some(recorder) = &self.recorder {
            watch(&mut fds, recorder.as_raw_fd(), libc::POLLIN, Role::Recorder);
        }
        if relaying {
            for (index, pump) in self.pumps.iter().enumerate() {
                if !pump.eof
                    && pump.buffer.len() < BUFFER_LIMIT
                    && (pump.from_agent || !pump.sink_gone)
                {
                    watch(&mut fds, pump.from, libc::POLLIN, Role::Read(index));
                }
                if !pump.buffer.is_empty() && !pump.sink_gone {
                    watch(&mut fds, pump.to, libc::POLLOUT, Role::Write(index));
                }
            }
        }
        // The controlling terminal is watched after the pumps: when the
        // command's output and its terminal are both readable in one turn,
        // the output is read (and enters the tail) first, which is the order
        // a script that prints and then prompts wrote them in.
        if let Some(controlling) = &self.controlling {
            if controlling.open
                && matches!(
                    self.phase,
                    Phase::Relaying | Phase::Draining | Phase::Lingering
                )
            {
                watch(
                    &mut fds,
                    controlling.master,
                    libc::POLLIN,
                    Role::Controlling,
                );
            }
        }
        let timeout = match self.phase {
            Phase::Detaching { since } => {
                DETACH_TIMEOUT.saturating_sub(since.elapsed()).as_millis().max(1) as libc::c_int
            }
            Phase::Lingering => GROUP_POLL.as_millis() as libc::c_int,
            _ => -1,
        };
        // SAFETY: polling a live array of pollfds.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            return; // EINTR
        }
        for (pollfd, role) in fds.iter().zip(roles) {
            if pollfd.revents == 0 {
                continue;
            }
            match role {
                Role::Signals => self.on_signals(),
                Role::Relay => self.on_relay(),
                Role::Recorder => self.on_recorder(),
                Role::Controlling => self.read_controlling(),
                Role::Read(index) => self.read_pump(index),
                Role::Write(index) => self.write_pump(index),
            }
        }
        if let Phase::Detaching { since } = self.phase {
            if since.elapsed() >= DETACH_TIMEOUT {
                self.log.event(
                    "keeper",
                    "detach_expired",
                    "no commit or abort; relaying again",
                );
                self.resume_relaying();
            }
        }
        self.progress();
    }

    /// Advance through the phases once the command has exited.
    fn progress(&mut self) {
        match self.phase {
            Phase::Draining => {
                if self.pumps.iter().filter(|pump| !pump.from_agent).all(Pump::done) {
                    self.finish_relaying();
                }
            }
            Phase::Lingering => {
                // SAFETY: kill(pgrp, 0) only checks for members.
                let empty = unsafe { libc::kill(-self.command, 0) } != 0;
                if empty && self.relay.is_none() {
                    self.send_recorder(&KeeperMessage::Goodbye, &[]);
                    self.log.event("keeper", "goodbye", "the command's group is empty");
                    // SAFETY: _exit has no preconditions.
                    unsafe { libc::_exit(0) }
                }
            }
            _ => {}
        }
    }

    /// Every output reached end-of-file: close the agent's descriptors (the
    /// agent sees end-of-file now) and wait for the group to empty.
    fn finish_relaying(&mut self) {
        self.pumps.clear();
        self.agent_fds.clear();
        self.own_fds.clear();
        self.terminal = None;
        self.controlling = None;
        self.command_stdin = None;
        self.command_outputs.clear();
        self.phase = Phase::Lingering;
        self.log.event("keeper", "relayed", "every output reached end-of-file");
    }

    fn on_signals(&mut self) {
        for signal in self.signals.drain() {
            match signal {
                libc::SIGCHLD => self.reap(),
                libc::SIGWINCH => self.copy_window_size(),
                signal => self.on_forwardable(signal),
            }
        }
    }

    /// A signal the relay forwards: while the relay lives it is the relay's
    /// to pass on (the keeper, in the same group, gets the group's signals
    /// too); after the relay exited the keeper passes it on to what is left
    /// of the command's group. A kept command's keeper is in a session of its
    /// own: a signal to it ends the command.
    fn on_forwardable(&mut self, signal: libc::c_int) {
        match self.phase {
            Phase::Kept => {
                if matches!(
                    signal,
                    libc::SIGTERM | libc::SIGINT | libc::SIGHUP | libc::SIGQUIT
                ) {
                    self.terminate_kept("the keeper was signalled");
                }
            }
            _ if self.relay.is_none() => {
                // SAFETY: kill(2) on the command's process group.
                unsafe { libc::kill(-self.command, signal) };
            }
            _ => {}
        }
    }

    /// The agent's terminal changed size: so does the command's (the kernel
    /// then signals its foreground group).
    fn copy_window_size(&self) {
        if let Some(terminal) = &self.terminal {
            // SAFETY: winsize query and setting on open terminals.
            unsafe {
                let mut size: libc::winsize = std::mem::zeroed();
                if libc::ioctl(terminal.outer, libc::TIOCGWINSZ, &mut size) == 0 {
                    libc::ioctl(terminal.master, libc::TIOCSWINSZ, &size);
                }
            }
        }
    }

    /// Collect the command's exit, if it exited.
    fn reap(&mut self) {
        if self.status.is_some() {
            self.reap_holder();
            return;
        }
        let Some(status) = self.poll_command_exit() else {
            return;
        };
        self.status = Some(status);
        self.log.event("keeper", "exited", &format!("wait status {status:#x}"));
        match self.phase {
            Phase::Kept => {
                self.send_recorder(
                    &KeeperMessage::Exited {
                        wait_status: status,
                    },
                    &[],
                );
                self.send_recorder(&KeeperMessage::Goodbye, &[]);
                // SAFETY: _exit has no preconditions.
                unsafe { libc::_exit(0) }
            }
            // A takeover in flight sees the exit at its commit (refused).
            Phase::Detaching { .. } => {}
            _ => self.command_exited(status),
        }
    }

    /// The command exited (not taken over): write its output so far to the
    /// agent, tell the relay how it ended, and keep relaying what is left.
    fn command_exited(&mut self, status: libc::c_int) {
        self.drain_outputs();
        let deadline = Instant::now() + FLUSH_TIMEOUT;
        self.flush_outputs(deadline);
        self.close_controlling();
        if let Some(terminal) = &mut self.terminal {
            // The agent's terminal is left as the command left its own.
            // SAFETY: termios query and setting on open terminals.
            unsafe {
                let mut last: libc::termios = std::mem::zeroed();
                if let Some(slave) = &terminal.slave {
                    if libc::tcgetattr(slave.as_raw_fd(), &mut last) == 0 {
                        libc::tcsetattr(terminal.outer, libc::TCSADRAIN, &last);
                    }
                }
            }
            // The master reports end-of-file once the leftovers close it too.
            terminal.slave = None;
        }
        if let Some(relay) = &self.relay {
            let _ = send(
                relay.as_raw_fd(),
                &ToRelay::Exited {
                    wait_status: status,
                },
                &[],
            );
        }
        self.relay_told = true;
        self.phase = Phase::Draining;
    }

    /// Read whatever the command's outputs hold now (non-blocking), and, on
    /// a terminal, what arrives at its master within [`TERMINAL_SETTLE`].
    fn drain_outputs(&mut self) {
        for index in 0..self.pumps.len() {
            if self.pumps[index].from_agent {
                continue;
            }
            loop {
                let before = self.pumps[index].buffer.len();
                self.read_pump_unbounded(index);
                if self.pumps[index].eof || self.pumps[index].buffer.len() == before {
                    break;
                }
            }
        }
        if let Some(master) = self.terminal.as_ref().map(|terminal| terminal.master) {
            while crate::protocol::wait_readable(master, TERMINAL_SETTLE).unwrap_or(false) {
                let Some(index) = self.pumps.iter().position(|pump| pump.from == master) else {
                    break;
                };
                let before = self.pumps[index].buffer.len();
                self.read_pump_unbounded(index);
                if self.pumps[index].eof || self.pumps[index].buffer.len() == before {
                    break;
                }
            }
        }
    }

    /// Write every output buffer to the agent, waiting at most until
    /// `deadline`. Returns whether everything was written.
    fn flush_outputs(&mut self, deadline: Instant) -> bool {
        loop {
            let pending: Vec<usize> = (0..self.pumps.len())
                .filter(|index| {
                    let pump = &self.pumps[*index];
                    !pump.from_agent && !pump.buffer.is_empty() && !pump.sink_gone
                })
                .collect();
            if pending.is_empty() {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let mut fds: Vec<libc::pollfd> = pending
                .iter()
                .map(|index| libc::pollfd {
                    fd: self.pumps[*index].to,
                    events: libc::POLLOUT,
                    revents: 0,
                })
                .collect();
            // SAFETY: polling a live array of pollfds.
            unsafe {
                libc::poll(
                    fds.as_mut_ptr(),
                    fds.len() as libc::nfds_t,
                    left.as_millis().min(100) as libc::c_int,
                )
            };
            for (pollfd, index) in fds.iter().zip(pending) {
                if pollfd.revents != 0 {
                    self.write_pump(index);
                }
            }
        }
    }

    fn read_pump(&mut self, index: usize) {
        if self.pumps[index].buffer.len() < BUFFER_LIMIT {
            self.read_pump_unbounded(index);
        }
    }

    /// One read from the pump's source into its buffer.
    fn read_pump_unbounded(&mut self, index: usize) {
        let pump = &mut self.pumps[index];
        if pump.eof {
            return;
        }
        let mut chunk = [0u8; 64 * 1024];
        // SAFETY: reading into a stack buffer. An agent-side source is read
        // only after poll reported it readable, so the read does not block.
        let read = unsafe { libc::read(pump.from, chunk.as_mut_ptr().cast(), chunk.len()) };
        if read > 0 {
            // Input the command no longer reads is dropped, so the agent never
            // blocks writing it.
            if !pump.sink_gone {
                pump.buffer.extend_from_slice(&chunk[..read as usize]);
            }
            // With a controlling terminal, the tail interleaves the command's
            // output with what it wrote to its terminal, so the output enters
            // it as it is read, in the order the keeper read the two.
            if pump.stdout && !pump.from_agent && self.controlling.is_some() {
                let read_bytes = chunk[..read as usize].to_vec();
                self.push_tail(&read_bytes, true);
            }
            return;
        }
        if read < 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) {
                return;
            }
            // EIO from a terminal master: every slave descriptor is closed.
        }
        pump.eof = true;
        self.end_command_stdin_if_drained(index);
    }

    /// The command's standard input ends with the agent's: once the agent's
    /// reached end-of-file and everything read from it was written.
    fn end_command_stdin_if_drained(&mut self, index: usize) {
        let pump = &self.pumps[index];
        if pump.from_agent
            && pump.eof
            && (pump.buffer.is_empty() || pump.sink_gone)
            && Some(pump.to) == self.command_stdin
        {
            self.close_command_stdin();
        }
    }

    /// Close the keeper's end of the command's standard input (end-of-file
    /// for the command).
    fn close_command_stdin(&mut self) {
        let Some(fd) = self.command_stdin.take() else {
            return;
        };
        self.own_fds.retain(|owned| owned.as_raw_fd() != fd);
    }

    /// Write what the pump's buffer holds, as its sink allows.
    fn write_pump(&mut self, index: usize) {
        let pump = &mut self.pumps[index];
        if pump.buffer.is_empty() || pump.sink_gone {
            return;
        }
        let result = write_to(pump.to, pump.sink, &pump.buffer);
        match result {
            Ok(written) => {
                if pump.stdout && written > 0 {
                    let start = written.saturating_sub(OUTPUT_TAIL_BYTES);
                    let relayed: Vec<u8> = pump.buffer[start..written].to_vec();
                    pump.buffer.drain(..written);
                    self.agent_last = relayed.last().copied();
                    // With a controlling terminal the output entered the tail
                    // as it was read (`read_pump_unbounded`).
                    if self.controlling.is_none() {
                        self.push_tail(&relayed, false);
                    }
                } else {
                    pump.buffer.drain(..written);
                }
            }
            Err(error) => {
                // The agent closed its end (or the command its input): what
                // arrives from now on has nowhere to go.
                self.log.event("keeper", "sink_gone", &format!("{}: {error}", pump.name));
                pump.sink_gone = true;
                pump.buffer.clear();
            }
        }
        if self.pumps[index].sink_gone && !self.pumps[index].from_agent {
            self.close_output_source(index);
        }
        self.end_command_stdin_if_drained(index);
    }

    /// The agent closed the end an output went to: the keeper closes the
    /// command's output too, so the command's next write fails (`EPIPE`, or
    /// `SIGPIPE`) as a write to the agent's would have. A terminal's master is
    /// kept: the agent's terminal hanging up reaches the command as the
    /// `SIGHUP` its relay forwards.
    fn close_output_source(&mut self, index: usize) {
        let source = self.pumps[index].from;
        if self.terminal.as_ref().is_some_and(|terminal| terminal.master == source) {
            return;
        }
        self.pumps[index].eof = true;
        self.command_outputs.retain(|fd| *fd != source);
        self.own_fds.retain(|owned| owned.as_raw_fd() != source);
    }

    /// A message from the relay, or its end.
    fn on_relay(&mut self) {
        let Some(relay) = &self.relay else {
            return;
        };
        let fd = relay.as_raw_fd();
        let gone = match self.relay_reader.fill(fd) {
            Ok(0) => true,
            Ok(_) => false,
            Err(error) => error.kind() != io::ErrorKind::WouldBlock,
        };
        while let Ok(Some(message)) = self.relay_reader.next_message::<ToKeeper>() {
            match message {
                ToKeeper::Released => {}
            }
        }
        if gone {
            self.relay = None;
            if !self.relay_told {
                // The relay died before the command ended: killed alone (a
                // harness's SIGKILL to its pid) or crashed. The command does
                // not outlive the call it belongs to.
                self.log.event(
                    "keeper",
                    "relay_gone",
                    "the relay ended before the command; killing the command's group",
                );
                // SAFETY: kill(2) on the command's process group.
                unsafe { libc::kill(-self.command, libc::SIGKILL) };
                self.relay_told = true;
            }
        }
    }

    /// A message from the recorder, or its end.
    fn on_recorder(&mut self) {
        let Some(recorder) = &self.recorder else {
            return;
        };
        let fd = recorder.as_raw_fd();
        let gone = match self.recorder_reader.fill(fd) {
            Ok(0) => true,
            Ok(_) => false,
            Err(error) => error.kind() != io::ErrorKind::WouldBlock,
        };
        loop {
            match self.recorder_reader.next_message::<RecorderMessage>() {
                Ok(Some(message)) => self.on_recorder_message(message),
                Ok(None) => break,
                Err(error) => {
                    self.log.event("keeper", "recorder_protocol", &error.to_string());
                    self.recorder = None;
                    break;
                }
            }
        }
        if gone {
            self.recorder = None;
            self.log.event("keeper", "recorder_gone", "the takeover connection closed");
            match self.phase {
                Phase::Detaching { .. } => self.resume_relaying(),
                Phase::Kept => self.terminate_kept("the recorder went away"),
                _ => {}
            }
        }
    }

    fn on_recorder_message(&mut self, message: RecorderMessage) {
        match (message, self.phase) {
            (RecorderMessage::Detach, Phase::Relaying) => self.detach(),
            (RecorderMessage::Detach, phase) => {
                self.refuse(&format!(
                    "the command is not running in the foreground ({phase:?})"
                ));
            }
            (RecorderMessage::Commit { block, exit_code }, Phase::Detaching { .. }) => {
                self.commit(block, exit_code);
            }
            (RecorderMessage::Abort, Phase::Detaching { .. }) => {
                self.log.event("keeper", "aborted", "relaying again");
                self.resume_relaying();
            }
            (other, phase) => {
                self.log.event("keeper", "unexpected", &format!("{other:?} in {phase:?}"))
            }
        }
    }

    /// Back from a takeover that did not happen: relay again, and act on an
    /// exit that arrived meanwhile.
    fn resume_relaying(&mut self) {
        self.phase = Phase::Relaying;
        if let Some(status) = self.status {
            self.command_exited(status);
        }
    }

    fn refuse(&mut self, reason: &str) {
        self.log.event("keeper", "refused", reason);
        self.send_recorder(
            &KeeperMessage::Refused {
                reason: reason.to_owned(),
            },
            &[],
        );
    }

    /// Phase one: stop relaying, write out what was read, and hand the
    /// recorder duplicates of the command's I/O.
    fn detach(&mut self) {
        self.reap();
        if self.status.is_some() || self.relay.is_none() {
            self.refuse("the command has already ended");
            return;
        }
        // With a controlling terminal, output still unread in the pipes is
        // taken first (it enters the tail as it is read), then the terminal:
        // the order a command that prints and then prompts wrote them in.
        if self.controlling.is_some() {
            self.drain_outputs();
        }
        if !self.flush_outputs(Instant::now() + FLUSH_TIMEOUT) {
            self.refuse("the agent is not reading the command's output");
            return;
        }
        // What the command wrote to its controlling terminal so far is in the
        // tail before it is handed over (the prompt it waits at).
        self.read_controlling();
        let controlling_master = self.controlling.as_ref().map(|controlling| controlling.master);
        let (io, sources): (DetachedIo, Vec<RawFd>) = match &self.terminal {
            Some(terminal) => {
                // SAFETY: winsize query on the master.
                let (cols, rows) = unsafe {
                    let mut size: libc::winsize = std::mem::zeroed();
                    libc::ioctl(terminal.master, libc::TIOCGWINSZ, &mut size);
                    (size.ws_col, size.ws_row)
                };
                (DetachedIo::Terminal { cols, rows }, vec![terminal.master])
            }
            None => {
                let mut sources: Vec<RawFd> = self.command_stdin.into_iter().collect();
                let outputs: Vec<RawFd> = self
                    .command_outputs
                    .iter()
                    .copied()
                    .filter(|fd| self.pumps.iter().any(|pump| pump.from == *fd && !pump.eof))
                    .collect();
                sources.extend(&outputs);
                let stdin = self.command_stdin.is_some();
                let outputs = outputs.len() as u8;
                match controlling_master {
                    Some(master) => {
                        sources.insert(0, master);
                        // SAFETY: winsize query on the master.
                        let (cols, rows) = unsafe {
                            let mut size: libc::winsize = std::mem::zeroed();
                            libc::ioctl(master, libc::TIOCGWINSZ, &mut size);
                            (size.ws_col, size.ws_row)
                        };
                        (
                            DetachedIo::ControllingTerminal {
                                cols,
                                rows,
                                stdin,
                                outputs,
                            },
                            sources,
                        )
                    }
                    None => (DetachedIo::Pipes { stdin, outputs }, sources),
                }
            }
        };
        let tail = self.tail.clone();
        if self.send_recorder(&KeeperMessage::Detached { io, tail }, &sources) {
            self.phase = Phase::Detaching {
                since: Instant::now(),
            };
            self.log.event("keeper", "detached", &format!("{io:?}"));
        }
    }

    /// Phase two: the command leaves the agent for good.
    fn commit(&mut self, block: String, exit_code: i32) {
        self.reap_quietly();
        if self.status.is_some() {
            self.refuse("the command ended before the takeover was committed");
            self.resume_relaying();
            return;
        }
        // The agent's terminal is handed back as the agent set it.
        if let Some(terminal) = &self.terminal {
            // SAFETY: restoring the saved settings on the agent's terminal.
            unsafe { libc::tcsetattr(terminal.outer, libc::TCSANOW, &terminal.saved) };
        }
        let newline_first = self.agent_last.is_some_and(|byte| byte != b'\n');
        // Out of the harness's session and process group: nothing the
        // harness does to its group reaches the keeper any more.
        // SAFETY: setsid in a process that leads no group.
        if unsafe { libc::setsid() } < 0 {
            self.log.event("keeper", "setsid", &io::Error::last_os_error().to_string());
        }
        // No copy of the agent's descriptors, and none of the command's I/O
        // (the recorder holds it), is left here.
        self.pumps.clear();
        self.agent_fds.clear();
        self.own_fds.clear();
        self.terminal = None;
        self.controlling = None;
        self.command_stdin = None;
        self.command_outputs.clear();
        self.relay_told = true;
        let mut released = false;
        if let Some(relay) = self.relay.take() {
            let told = send(
                relay.as_raw_fd(),
                &ToRelay::Release {
                    block,
                    newline_first,
                    exit_code,
                },
                &[],
            );
            if told.is_ok() {
                let mut reader = std::mem::take(&mut self.relay_reader);
                released = matches!(
                    reader.recv::<ToKeeper>(relay.as_raw_fd(), RELEASE_TIMEOUT),
                    Ok(ToKeeper::Released)
                );
            }
        }
        self.phase = Phase::Kept;
        self.log.event(
            "keeper",
            "committed",
            &format!("relay released: {released}"),
        );
        self.send_recorder(
            &KeeperMessage::Committed {
                relay_released: released,
            },
            &[],
        );
        if self.recorder.is_none() {
            self.terminate_kept("the recorder went away during the takeover");
        }
    }

    /// [`Self::reap`] without acting on the exit.
    fn reap_quietly(&mut self) {
        if self.status.is_none() {
            self.status = self.poll_command_exit();
        }
    }

    /// The command's raw wait status, if it has exited (without blocking):
    /// reaped by the keeper, or, for a command with a session holder,
    /// reported by the holder over its status pipe.
    fn poll_command_exit(&mut self) -> Option<libc::c_int> {
        if let Some(holder) = &mut self.holder {
            return holder.poll_exit(&mut self.holder_status);
        }
        let mut status = 0;
        // SAFETY: waitpid on our child, without blocking.
        let reaped = unsafe { libc::waitpid(self.command, &mut status, libc::WNOHANG) };
        (reaped == self.command).then_some(status)
    }

    /// Reap the session holder once it has exited (it does right after its
    /// report), so it leaves no zombie behind while the keeper lingers.
    fn reap_holder(&mut self) {
        if let Some(holder) = &mut self.holder {
            holder.try_reap();
        }
    }

    /// Read what the command wrote to its controlling terminal into the tail
    /// (it never reaches the agent: without the terminal it had nowhere to
    /// go). End-of-file or `EIO` (no slave open any more) stops the reading.
    fn read_controlling(&mut self) {
        let Some(controlling) = &self.controlling else {
            return;
        };
        let master = controlling.master;
        let mut chunk = [0u8; 4096];
        loop {
            // SAFETY: a non-blocking read into a stack buffer.
            let read = unsafe { libc::read(master, chunk.as_mut_ptr().cast(), chunk.len()) };
            if read > 0 {
                let bytes = chunk[..read as usize].to_vec();
                self.push_tail(&bytes, false);
                continue;
            }
            if read < 0
                && matches!(
                    io::Error::last_os_error().kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                )
            {
                return;
            }
            if let Some(controlling) = &mut self.controlling {
                controlling.open = false;
            }
            return;
        }
    }

    /// The command exited: its controlling terminal is read one last time
    /// and closed. Nothing can take the command over any more, and a leftover
    /// of it that reads the terminal (its session lost its leader with the
    /// holder) would otherwise wait for good on Linux; with the master closed
    /// its reads fail (`EIO`) and its opens of `/dev/tty` fail, as they did
    /// before it had a terminal. The holder handed the foreground back to its
    /// own group before it reported the exit, so the hang-up reaches none of
    /// the command's leftovers.
    fn close_controlling(&mut self) {
        self.read_controlling();
        if let Some(controlling) = self.controlling.take() {
            self.own_fds.retain(|owned| owned.as_raw_fd() != controlling.master);
        }
    }

    /// Add `bytes` to the tail (at most [`OUTPUT_TAIL_BYTES`]). `translate`:
    /// they are a pipe's, and the tail is terminal output (a command with a
    /// controlling terminal), so each bare newline is written as a terminal
    /// writes it, a carriage return first.
    fn push_tail(&mut self, bytes: &[u8], translate: bool) {
        for &byte in bytes {
            if translate && byte == b'\n' && self.tail_last != b'\r' {
                self.tail.push(b'\r');
            }
            self.tail.push(byte);
            self.tail_last = byte;
        }
        let excess = self.tail.len().saturating_sub(OUTPUT_TAIL_BYTES);
        self.tail.drain(..excess);
    }

    /// A kept command whose recorder is gone: nobody owns it any more, so it
    /// is terminated (`SIGTERM` to its group, `SIGKILL` after a grace).
    fn terminate_kept(&mut self, why: &str) -> ! {
        self.log.event("keeper", "terminate_kept", why);
        // SAFETY: signalling the command's group.
        unsafe { libc::kill(-self.command, libc::SIGTERM) };
        let deadline = Instant::now() + TERMINATE_GRACE;
        while Instant::now() < deadline {
            if self.poll_command_exit().is_some() {
                // SAFETY: ending what is left of the command's group.
                unsafe {
                    libc::kill(-self.command, libc::SIGKILL);
                    libc::_exit(0)
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: killing the command's group.
        unsafe { libc::kill(-self.command, libc::SIGKILL) };
        let deadline = Instant::now() + TERMINATE_GRACE;
        while Instant::now() < deadline && self.poll_command_exit().is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: _exit has no preconditions.
        unsafe { libc::_exit(0) }
    }
}

/// What a `poll` slot is for.
#[derive(Debug, Clone, Copy)]
enum Role {
    Signals,
    Controlling,
    Relay,
    Recorder,
    Read(usize),
    Write(usize),
}

/// The descriptor each of the command's 0, 1 and 2 gets, and the command-side
/// ends the keeper holds until the command is started.
#[derive(Debug, Default)]
struct CommandFds {
    fds: [Option<RawFd>; 3],
    held: Vec<OwnedFd>,
}

/// A pipe or a socket pair, matching what the agent gave: `(first, second)`
/// where a pipe's first end reads and its second writes.
fn channel(kind: StdioKind) -> io::Result<(OwnedFd, OwnedFd)> {
    match kind {
        StdioKind::Socket => crate::protocol::socket_pair(),
        _ => pipe(),
    }
}

/// Write `data` to `fd` as `sink` allows; the bytes written (possibly 0).
fn write_to(fd: RawFd, sink: Sink, data: &[u8]) -> io::Result<usize> {
    let (len, written) = match sink {
        Sink::AgentPipe => {
            let len = data.len().min(libc::PIPE_BUF);
            // SAFETY: writing a slice of a live buffer.
            (len, unsafe { libc::write(fd, data.as_ptr().cast(), len) })
        }
        Sink::AgentSocket => {
            // SAFETY: a non-blocking send of a live buffer.
            (data.len(), unsafe {
                libc::send(
                    fd,
                    data.as_ptr().cast(),
                    data.len(),
                    libc::MSG_DONTWAIT | SEND_FLAGS,
                )
            })
        }
        Sink::AgentFile | Sink::Own => {
            // SAFETY: writing a live buffer.
            (data.len(), unsafe {
                libc::write(fd, data.as_ptr().cast(), data.len())
            })
        }
    };
    let _ = len;
    if written >= 0 {
        return Ok(written as usize);
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    ) {
        return Ok(0);
    }
    Err(error)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SEND_FLAGS: libc::c_int = 0;

/// A new pseudo-terminal: `(master, slave)`, both close-on-exec.
pub(crate) fn open_pty() -> io::Result<(OwnedFd, OwnedFd)> {
    // SAFETY: the POSIX pseudo-terminal calls; ptsname's static buffer is
    // read at once (the keeper is single-threaded).
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if master < 0 {
            return Err(io::Error::last_os_error());
        }
        let master = OwnedFd::from_raw_fd(master);
        crate::protocol::set_cloexec(master.as_raw_fd());
        if libc::grantpt(master.as_raw_fd()) != 0 || libc::unlockpt(master.as_raw_fd()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let name = libc::ptsname(master.as_raw_fd());
        if name.is_null() {
            return Err(io::Error::last_os_error());
        }
        let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        if slave < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((master, OwnedFd::from_raw_fd(slave)))
    }
}
