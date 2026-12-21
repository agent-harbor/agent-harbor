// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production [`CommandTakeover`]: `ah-command-relay`'s takeover socket
//! (Agent Notification Channel M11 phase 2b; `specs/Agent-Anti-Halting.md` §
//! "Interactive Process Background Management" → "Implementation").
//!
//! The recorder binds a [`RelayTakeover`] for a session whose commands can be
//! taken over and names its socket and the relay binary in the agent's
//! environment ([`RelayTakeover::agent_environment`]); the command-trace shim
//! in the agent then runs every command it starts under a relay. When the
//! live monitor concludes a stall with the `auto_background` delivery, it
//! hands the command to [`CommandTakeover::take_over`]: the command's keeper
//! stops relaying and hands its I/O over, which becomes the taken-over
//! command's [`TerminalSession`] (its pseudo-terminal, or its pipes); the
//! block is rendered with what the command last printed; and the keeper
//! commits — the agent's tool call returns the block with the synthetic exit
//! code while the command keeps running, now the session's.

use std::path::{Path, PathBuf};

use ah_background_proc::{SYNTHETIC_EXIT_CODE, TerminalSession};
use ah_command_relay::{DetachedIo, Detachment, TakeoverServer};
use ah_command_trace_proto::command_relay::{
    RELAY_BINARY_NAME, RELAY_PATH_ENV, TAKEOVER_SOCKET_ENV,
};

use super::live_anti_halting::{CommandTakeover, TakeoverRequest, TakeoverUnavailable};

/// The most lines of the command's last output quoted in the block.
const LAST_OUTPUT_LINES: usize = 10;

/// The takeover transport of one recorded session.
#[derive(Debug)]
pub struct RelayTakeover {
    server: TakeoverServer,
    relay: PathBuf,
}

impl RelayTakeover {
    /// Listen on `socket` (which must not exist yet) for the relays of the
    /// session's commands, which run as `relay`.
    ///
    /// # Errors
    ///
    /// Binding the socket.
    pub fn bind(socket: &Path, relay: PathBuf) -> std::io::Result<Self> {
        Ok(Self {
            server: TakeoverServer::bind(socket)?,
            relay,
        })
    }

    /// The variables that make the shim in the agent run its commands under
    /// the relay: the takeover socket and the relay binary.
    #[must_use]
    pub fn agent_environment(&self) -> Vec<(String, String)> {
        vec![
            (
                TAKEOVER_SOCKET_ENV.to_owned(),
                self.server.socket_path().to_string_lossy().into_owned(),
            ),
            (
                RELAY_PATH_ENV.to_owned(),
                self.relay.to_string_lossy().into_owned(),
            ),
        ]
    }

    /// The relay binary the session's commands run as: the shim starts each
    /// relay with this path as its `argv[0]` (`RELAY_PATH_ENV`), which is how
    /// a process listing recognises one.
    #[must_use]
    pub fn relay_path(&self) -> &Path {
        &self.relay
    }

    /// The relayed commands running now (by pid).
    #[must_use]
    pub fn relayed_commands(&self) -> Vec<u32> {
        self.server.registered()
    }
}

impl CommandTakeover for RelayTakeover {
    fn take_over(&self, request: TakeoverRequest<'_>) -> Result<(), TakeoverUnavailable> {
        let TakeoverRequest {
            pid,
            block,
            reserve,
            ..
        } = request;
        self.server
            .take_over(pid, move |detachment| {
                let (terminal, block) =
                    session_and_block(detachment, block).map_err(|error| error.to_string())?;
                // Ownership is taken here, between the detach and the commit:
                // after this returns `Ok` the keeper releases the agent's
                // call, and the monitor already holds the tree.
                reserve(pid, Some(terminal))?;
                Ok(((), block.render(), SYNTHETIC_EXIT_CODE))
            })
            .map_err(|error| TakeoverUnavailable(error.to_string()))?;
        Ok(())
    }

    fn taken_over_exits(&self) -> Vec<(u32, i32)> {
        self.server
            .take_exits()
            .into_iter()
            .map(|exit| (exit.command_pid, exit.wait_status))
            .collect()
    }
}

/// What the recorder makes of a keeper's detachment: the command's terminal
/// session and the block to release the agent's call with.
///
/// The block's last output, when the monitor had none, is what the command
/// printed last (the keeper's tail). Its `ASK THE USER` section is offered
/// only when the command has a pseudo-terminal a person can type into: its
/// standard streams' own, or the controlling terminal a Claude Code command
/// is given (`specs/Agent-Anti-Halting.md` AAH-AREQ9).
fn session_and_block(
    detachment: Detachment,
    block: &ah_background_proc::AntiHaltBlock,
) -> std::io::Result<(TerminalSession, ah_background_proc::AntiHaltBlock)> {
    // A pipe-backed command's tail is a pipe's bytes; the others' are a
    // terminal's (a controlling-terminal keeper writes the pipes' newlines
    // into its tail as a terminal does).
    let translate_newlines = matches!(detachment.io, DetachedIo::Pipes { .. });
    let cols = match detachment.io {
        DetachedIo::Terminal { cols, rows }
        | DetachedIo::ControllingTerminal { cols, rows, .. } => screen_size(cols, rows).0,
        DetachedIo::Pipes { .. } => ah_background_proc::pty_screen::DEFAULT_COLS,
    };
    let mut block = block.clone();
    block.on_pseudo_terminal = !matches!(detachment.io, DetachedIo::Pipes { .. });
    if block.last_output.is_empty() {
        block.last_output = ah_background_proc::pty_screen::rendered_lines(
            &detachment.tail,
            translate_newlines,
            cols,
            LAST_OUTPUT_LINES,
        );
    }
    let terminal = terminal_of(detachment)?;
    Ok((terminal, block))
}

/// The screen size to render a taken-over terminal at: the one its keeper
/// reported, or the default for a dimension that is 0.
///
/// A pseudo-terminal nobody sized reports 0 × 0 (`openpty` without a window
/// size, as Python's `os.openpty` does). Rendered at that size the screen
/// would be one cell, and its last output — what `pty-snapshot`, the secret
/// prompt check, the inbox item and the agent's `command.returned` line read
/// — would come out empty.
fn screen_size(cols: u16, rows: u16) -> (u16, u16) {
    let or_default = |value: u16, default: u16| if value == 0 { default } else { value };
    (
        or_default(cols, ah_background_proc::pty_screen::DEFAULT_COLS),
        or_default(rows, ah_background_proc::pty_screen::DEFAULT_ROWS),
    )
}

/// The taken-over command's terminal, from the I/O its keeper handed over.
///
/// The screen starts with what the command printed before the takeover (the
/// keeper's tail, the same bytes the block quotes), so `ah agent pty-snapshot`
/// shows the prompt it is waiting at rather than a blank screen.
fn terminal_of(detachment: Detachment) -> std::io::Result<TerminalSession> {
    let Detachment {
        command_pid,
        io,
        fds,
        tail,
        ..
    } = detachment;
    let mut fds = fds.into_iter();
    match io {
        DetachedIo::Terminal { cols, rows } => {
            let master =
                fds.next().ok_or_else(|| std::io::Error::other("the keeper sent no terminal"))?;
            let (cols, rows) = screen_size(cols, rows);
            TerminalSession::new(master, cols, rows, &tail)
        }
        DetachedIo::ControllingTerminal {
            cols, rows, stdin, ..
        } => {
            let master =
                fds.next().ok_or_else(|| std::io::Error::other("the keeper sent no terminal"))?;
            let stdin = if stdin { fds.next() } else { None };
            let (cols, rows) = screen_size(cols, rows);
            TerminalSession::with_controlling_terminal(
                master,
                stdin,
                fds.collect(),
                cols,
                rows,
                &tail,
            )
        }
        DetachedIo::Pipes { stdin, .. } => {
            let stdin = if stdin { fds.next() } else { None };
            TerminalSession::from_pipes(
                stdin,
                fds.collect(),
                command_pid,
                ah_background_proc::pty_screen::DEFAULT_COLS,
                ah_background_proc::pty_screen::DEFAULT_ROWS,
                &tail,
            )
        }
    }
}

/// Where the relay binary is: `AH_COMMAND_RELAY_PATH`, else beside the
/// running executable (an installation's `bin/`, or Cargo's `target/<profile>`
/// for a workspace build, whose `deps/` holds the test executables), else its
/// parent directory. `None` when it is not there: no command is interposed
/// on, and in-band conclusions are delivered on the queue.
#[must_use]
pub fn find_relay_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AH_COMMAND_RELAY_PATH").map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let found = [Some(dir), dir.parent()]
        .into_iter()
        .flatten()
        .map(|dir| dir.join(RELAY_BINARY_NAME))
        .find(|candidate| candidate.is_file());
    found
}

#[cfg(all(test, unix))]
mod supervisor_marker_tests {
    /// The shim's exclusion of the command supervisor's re-execution
    /// (`ah_command_trace_proto::command_relay::is_command_supervisor`) names the
    /// same argument the supervisor is started with and the monitor recognises.
    #[test]
    fn the_supervisor_argument_is_the_one_the_shim_excludes() {
        assert_eq!(
            ah_command_trace_proto::command_relay::COMMAND_SUPERVISOR_ARGUMENT,
            ah_proc_contain::command_supervisor::ARGUMENT
        );
    }
}

#[cfg(all(test, unix))]
mod controlling_terminal_tests {
    //! The recorder's side of a Claude Code command's controlling terminal
    //! (`specs/Agent-Anti-Halting.md` AAH-AREQ9). The keeper is played by the
    //! test, with real descriptors: a real shell runs on pipes in a session
    //! whose controlling terminal is a pseudo-terminal the test opened, as the
    //! keeper's session holder starts it, and the test hands over what a keeper
    //! hands over (the master, then the pipes, and the tail it read). No mock:
    //! the shell, the terminal and the session are real.

    use std::io::Read as _;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use ah_background_proc::{AntiHaltBlock, KeySequence};
    use ah_command_relay::{DetachedIo, Detachment};

    use super::session_and_block;

    fn open_pty() -> (OwnedFd, OwnedFd) {
        // SAFETY: the POSIX pseudo-terminal calls, single use.
        unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(master >= 0);
            assert_eq!(libc::grantpt(master), 0);
            assert_eq!(libc::unlockpt(master), 0);
            let name = libc::ptsname(master);
            assert!(!name.is_null());
            let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
            assert!(slave >= 0);
            (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        }
    }

    /// Read `master` until `done` holds for what was read, at most 10 s.
    fn read_master_until(master: &OwnedFd, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !done(&seen) {
            let mut pollfd = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: polling and reading one valid descriptor.
            unsafe {
                if libc::poll(&mut pollfd, 1, 50) <= 0 {
                    continue;
                }
                let mut buffer = [0u8; 1024];
                let read = libc::read(master.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len());
                if read <= 0 {
                    break;
                }
                seen.extend_from_slice(&buffer[..read as usize]);
            }
        }
        seen
    }

    fn block() -> AntiHaltBlock {
        AntiHaltBlock {
            command: "sudo true".into(),
            command_id: "cmd-cct1".into(),
            pid: 1,
            classification: "interactive".into(),
            confidence: None,
            last_output: Vec::new(),
            auto_terminate_in: Duration::from_secs(300),
            alternatives: Vec::new(),
            show_alternatives: false,
            on_pseudo_terminal: false,
        }
    }

    /// A taken-over command with a controlling terminal is a terminal for the
    /// recorder: its block offers ASK THE USER and quotes the prompt, the
    /// session's screen ends with the prompt, and keys typed into the session
    /// answer the prompt on `/dev/tty`, after which what the command prints on
    /// its standard output reaches the same screen.
    #[test]
    fn test_a_controlling_terminal_takeover_offers_ask_user_and_reaches_the_prompt() {
        let (master, slave) = open_pty();
        let slave_fd = slave.as_raw_fd();
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "echo starting; printf '[sudo] password for tester: ' >/dev/tty; \
                 IFS= read -r secret </dev/tty; echo \"accepted $secret\"",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: setsid and TIOCSCTTY in the forked child before exec, as the
        // keeper's session holder does (here the command leads its session;
        // what is under test is the recorder's side).
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 || libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().expect("spawn the shell");
        drop(slave);
        let stdin: OwnedFd = child.stdin.take().expect("stdin").into();
        let mut stdout = child.stdout.take().expect("stdout");
        // The keeper relayed `starting` to the agent and read the prompt from
        // the terminal: its tail holds both, the pipe's newline written as a
        // terminal writes it.
        let mut first = [0u8; 9];
        stdout.read_exact(&mut first).expect("the command's first line");
        assert_eq!(&first, b"starting\n");
        let prompt = read_master_until(&master, |seen| {
            String::from_utf8_lossy(seen).contains("password for tester: ")
        });
        let mut tail = b"starting\r\n".to_vec();
        tail.extend_from_slice(&prompt);
        let detachment = Detachment {
            command_pid: child.id(),
            keeper_pid: 0,
            io: DetachedIo::ControllingTerminal {
                cols: 80,
                rows: 24,
                stdin: true,
                outputs: 1,
            },
            fds: vec![master, stdin, stdout.into()],
            tail,
        };
        let (terminal, block) = session_and_block(detachment, &block()).expect("the session");
        assert!(terminal.is_terminal(), "the command has a terminal");
        assert!(block.on_pseudo_terminal);
        let rendered = block.render();
        assert!(rendered.contains("ASK THE USER"), "{rendered}");
        assert_eq!(
            block.last_output.last().map(|line| line.trim_end().to_owned()),
            Some("[sudo] password for tester:".to_owned()),
            "{rendered}"
        );
        assert_eq!(
            terminal.prompt_line().map(|line| line.trim_end().to_owned()),
            Some("[sudo] password for tester:".to_owned())
        );
        terminal
            .send_keys(&KeySequence::from_text("hunter2").enter())
            .expect("type the answer");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut screen = Vec::new();
        while Instant::now() < deadline {
            screen = terminal.snapshot(10).recent_output;
            if screen.iter().any(|line| line.contains("accepted hunter2")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            screen.iter().any(|line| line.contains("accepted hunter2")),
            "the answer reached /dev/tty and the output reached the screen: {screen:?}"
        );
        let status = child.wait().expect("wait");
        assert!(status.success(), "{status:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::screen_size;
    use ah_background_proc::pty_screen::{DEFAULT_COLS, DEFAULT_ROWS};

    /// A terminal nobody sized is rendered at the default size, not as one
    /// cell; a sized one keeps its size, dimension by dimension.
    #[test]
    fn an_unsized_terminal_is_rendered_at_the_default_size() {
        assert_eq!(screen_size(0, 0), (DEFAULT_COLS, DEFAULT_ROWS));
        assert_eq!(screen_size(132, 0), (132, DEFAULT_ROWS));
        assert_eq!(screen_size(0, 50), (DEFAULT_COLS, 50));
        assert_eq!(screen_size(100, 40), (100, 40));
    }
}
