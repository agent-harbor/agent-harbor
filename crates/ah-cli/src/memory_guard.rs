// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which `ah` processes watch their own memory, and starting the watch
//! (specs/Process-Memory-Bounds.md, PMB-AREQ2).
//!
//! The long-lived `ah` processes each start an
//! [`ah_memory_guard::MemoryGuard`], under a component name that also names
//! the variable that overrides their cap (`AH_MEMORY_CAP_<COMPONENT>`):
//!
//! - `agent-recorder`: a direct agent launcher (`ah claude`, `ah codex`, …)
//!   that records, and `ah agent record`, which the daemon and `ah task`
//!   start for their sessions;
//! - `agent-launcher`: the `--no-record` launcher a recorder starts for the
//!   agent;
//! - `daemon`: `ah daemon serve`.
//!
//! Short commands do not: they end long before a leak could matter, and a
//! guard thread would only add a thread to processes that may `fork`.

use tracing::warn;

use crate::daemon::DaemonSubcommands;
use crate::{AgentCommands, Commands};

/// The component of a direct agent launcher with these flags.
fn launcher_component(flags: &crate::common_agent_flags::CommonAgentFlags) -> &'static str {
    if flags.no_record {
        "agent-launcher"
    } else {
        "agent-recorder"
    }
}

/// The component name the guard of `command` logs under, or `None` when
/// `command` does not run a guard.
pub fn guarded_component(command: Option<&Commands>) -> Option<&'static str> {
    match command? {
        Commands::Claude(args) => Some(launcher_component(&args.common)),
        Commands::Codex(args) => Some(launcher_component(&args.common)),
        Commands::Copilot(args) => Some(launcher_component(&args.common)),
        Commands::GeminiAgent(args) => Some(launcher_component(&args.common)),
        Commands::GooseAgent(args) => Some(launcher_component(&args.common)),
        Commands::GrokAgent(args) => Some(launcher_component(&args.common)),
        Commands::MuseAgent(args) => Some(launcher_component(&args.common)),
        Commands::AmpAgent(args) => Some(launcher_component(&args.common)),
        Commands::Cursor(args) => Some(launcher_component(&args.common)),
        Commands::CursorAgent(args) => Some(launcher_component(&args.common)),
        Commands::CursorGui(args) => Some(launcher_component(&args.common)),
        Commands::AntigravityGui(args) => Some(launcher_component(&args.common)),
        Commands::OpencodeAgent(args) => Some(launcher_component(&args.common)),
        Commands::QwenAgent(args) => Some(launcher_component(&args.common)),
        Commands::AgyAgent(args) => Some(launcher_component(&args.common)),
        Commands::Agent { subcommand }
            if matches!(subcommand.as_ref(), AgentCommands::Record(_)) =>
        {
            Some("agent-recorder")
        }
        Commands::Daemon(args) if matches!(args.command, DaemonSubcommands::Serve(_)) => {
            Some("daemon")
        }
        _ => None,
    }
}

// The ceilings live with the guard so the daemon's spawner, which places the
// daemon in a unit of its own (PMB-AREQ4), resolves the same cap.
pub use ah_memory_guard::{
    DAEMON_DEFAULT_CAP_CEILING, DAEMON_DEFAULT_CAP_FLOOR, default_cap_ceiling, default_cap_floor,
};

/// Start the memory guard `command` runs, if any, as `AH_MEMORY_CAP` (or the
/// component's own variable) configures it. Over its cap the guard stops the
/// process with `SIGTERM`, which the wrappers and the daemon handle by
/// shutting down cleanly.
pub fn start_for(command: Option<&Commands>) {
    let Some(component) = guarded_component(command) else {
        return;
    };
    let Some(guard) = ah_memory_guard::MemoryGuard::from_env_for(component) else {
        return;
    };
    if let Err(error) = guard.spawn() {
        warn!(component, %error, "could not start the memory guard; the process runs unguarded");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    /// The component `ah <args>` runs its guard under. Parsed on the stack
    /// `ah` itself parses on (`run_on_entrypoint_stack`): building and
    /// matching the whole `ah` command tree in a debug build needs more than
    /// a test thread's 2 MiB.
    fn component(args: &[&str]) -> Option<&'static str> {
        let argv: Vec<String> =
            std::iter::once("ah").chain(args.iter().copied()).map(str::to_string).collect();
        ah_core::async_entrypoint::run_on_entrypoint_stack("ah-cli-parse", move || {
            let cli = crate::Cli::try_parse_from(argv).expect("parse");
            guarded_component(cli.command.as_ref())
        })
        .expect("spawn the ah CLI parse thread")
    }

    #[test]
    fn wrappers_and_the_daemon_are_guarded() {
        assert_eq!(component(&["claude"]), Some("agent-recorder"));
        assert_eq!(
            component(&["claude", "--no-record", "--", "x"]),
            Some("agent-launcher")
        );
        assert_eq!(component(&["codex"]), Some("agent-recorder"));
        assert_eq!(
            component(&["agent", "record", "true"]),
            Some("agent-recorder")
        );
        assert_eq!(component(&["daemon", "serve"]), Some("daemon"));
    }

    /// The daemon's default cap lies between 4 GiB and 8 GiB; the wrappers'
    /// stops at 8 GiB with no floor.
    #[test]
    fn the_daemon_default_lies_between_4_and_8_gib() {
        assert_eq!(default_cap_floor("daemon"), 4 * 1024 * 1024 * 1024);
        assert_eq!(default_cap_ceiling("daemon"), 8 * 1024 * 1024 * 1024);
        assert_eq!(default_cap_floor("agent-recorder"), 0);
        assert_eq!(
            default_cap_ceiling("agent-recorder"),
            ah_memory_guard::DEFAULT_CAP_CEILING
        );
        assert_eq!(
            default_cap_ceiling("agent-launcher"),
            ah_memory_guard::DEFAULT_CAP_CEILING
        );
    }

    #[test]
    fn short_commands_are_not() {
        assert_eq!(guarded_component(None), None);
        assert_eq!(component(&["daemon", "status"]), None);
    }
}
