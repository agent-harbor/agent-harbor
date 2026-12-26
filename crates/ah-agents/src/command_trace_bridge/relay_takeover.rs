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
                // The start the server pinned when the command's keeper
                // registered it: the tree is reserved only while the pid
                // still names that process, and only for the command asked for.
                if detachment.command_pid != pid {
                    return Err(format!(
                        "the keeper detached pid {}, not the command asked for",
                        detachment.command_pid
                    ));
                }
                let command_start = detachment.command_start;
                let translate_newlines = !matches!(detachment.io, DetachedIo::Terminal { .. });
                let cols = match detachment.io {
                    DetachedIo::Terminal { cols, rows } => screen_size(cols, rows).0,
                    DetachedIo::Pipes { .. } => ah_background_proc::pty_screen::DEFAULT_COLS,
                };
                let mut block = block.clone();
                // Only a command on a pseudo-terminal can be handed to a
                // person, so only its block offers `ah agent ask-user`.
                block.on_pseudo_terminal = matches!(detachment.io, DetachedIo::Terminal { .. });
                if block.last_output.is_empty() {
                    block.last_output = ah_background_proc::pty_screen::rendered_lines(
                        &detachment.tail,
                        translate_newlines,
                        cols,
                        LAST_OUTPUT_LINES,
                    );
                }
                let terminal = terminal_of(detachment).map_err(|error| error.to_string())?;
                // Ownership is taken here, between the detach and the commit:
                // after this returns `Ok` the keeper releases the agent's
                // call, and the monitor already holds the tree.
                reserve(pid, command_start, Some(terminal))?;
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
