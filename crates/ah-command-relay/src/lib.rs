// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `auto_background` takeover transport (`specs/Agent-Anti-Halting.md` §
//! "Interactive Process Background Management" → "Implementation"; Agent
//! Notification Channel M11 phase 2b).
//!
//! A running process's descriptors cannot be moved from outside it, and a
//! process that has executed its program cannot be moved to another process
//! group or session, so a hung foreground command can only be detached from
//! the agent waiting on it if that was **prepared when it was spawned**. In a
//! session that can take commands over, the command-trace shim rewrites every
//! command the agent spawns (`ah_command_trace_proto::command_relay`) into
//! this crate's binary, `ah-command-relay`:
//!
//! ```text
//! agent ──waits on──► relay ─fork─► keeper ─fork+exec─► command
//!   ▲ fds 0/1/2 ◄─────────┘          │  ▲   own fds 0/1/2  (own session)
//!   └────────── relayed by ──────────┘  └─ takeover socket ─► recorder
//! ```
//!
//! * the **[relay](relay)** is the agent's direct child and the process its
//!   tool call waits on. It mirrors the command's exit exactly, forwards the
//!   signals it is sent to the command's group, and at a takeover writes the
//!   `[AH-ANTI-HALT]` block and exits normally with the synthetic code;
//! * the **[keeper](keeper)** runs the command in a session of its own on
//!   descriptors of its own ([`stdio`]: a pseudo-terminal for a terminal,
//!   pipes or socket pairs otherwise) and relays them to the agent's; at a
//!   takeover it hands them to the recorder and leaves the agent for good;
//! * the recorder's **[`server::TakeoverServer`]** registers every relayed
//!   command, drives a takeover in two phases ([`protocol`]) so that a
//!   failure at any step leaves the command relayed as before and nothing
//!   reaches the agent, and kills a command whose keeper the harness killed.
//!
//! A command that cannot be taken over is run by the relay **in its own
//! place** (`execve`, nothing left between the agent and the command).
//!
//! Unix only: everything here is built on Unix process, terminal and socket
//! semantics; elsewhere the crate is empty and the shim never rewrites.

#![cfg(unix)]

#[cfg(all(test, target_os = "linux"))]
mod cloexec_tests;
pub mod keeper;
pub mod log;
pub mod protocol;
pub mod relay;
pub mod server;
pub mod signals;
pub mod stdio;
#[cfg(test)]
mod test_log;
/// Checks the tests of this transport share (a stale helper binary is a
/// vacuous test).
pub mod testing;

pub use protocol::{DetachedIo, OUTPUT_TAIL_BYTES};
pub use server::{Detachment, TakenOverExit, TakeoverRefused, TakeoverServer};
