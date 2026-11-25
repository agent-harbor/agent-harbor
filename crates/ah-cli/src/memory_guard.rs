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

/// The default cap's ceiling for `component` when no cap variable is set.
///
/// The daemon's is 2 GiB, a quarter of the 8 GiB other components get: a
/// healthy daemon stays at 0.4-0.8 GB (nixos-ci-bare-004, 2026-11-23/24,
/// 0.5 GB after 3 h 22 min), while the 8 GiB default let the daemon on a
/// 30 GB workstation reach 6.7 GB and wedge it for ten hours before the kernel
/// killed it (AH-MEM-CAP). At 2 GiB the same growth (1.8 GB/h) stops the
/// daemon within the hour and leaves the host's memory to its sessions; a
/// stopped daemon is started again by the next `ah` command that needs it
/// (specs/Process-Memory-Bounds.md, PMB-AREQ2).
pub fn default_cap_ceiling(component: &str) -> u64 {
    match component {
        "daemon" => DAEMON_DEFAULT_CAP_CEILING,
        _ => ah_memory_guard::DEFAULT_CAP_CEILING,
    }
}

/// The daemon's default cap ceiling ([`default_cap_ceiling`]).
pub const DAEMON_DEFAULT_CAP_CEILING: u64 = 2 * 1024 * 1024 * 1024;

/// Start the memory guard `command` runs, if any, as `AH_MEMORY_CAP` (or the
/// component's own variable) configures it. Over its cap the guard stops the
/// process with `SIGTERM`, which the wrappers and the daemon handle by
/// shutting down cleanly.
pub fn start_for(command: Option<&Commands>) {
    let Some(component) = guarded_component(command) else {
        return;
    };
    let Some(guard) =
        ah_memory_guard::MemoryGuard::from_env_up_to(component, default_cap_ceiling(component))
    else {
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

    /// The daemon's default cap stops at 2 GiB, the wrappers' at 8 GiB.
    #[test]
    fn the_daemon_has_the_lower_default_ceiling() {
        assert_eq!(default_cap_ceiling("daemon"), 2 * 1024 * 1024 * 1024);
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
