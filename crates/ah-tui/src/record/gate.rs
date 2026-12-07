// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's end of the gate link (`ah_recorder::gate_link`,
//! `specs/Sandboxing/Sudo-Broker.md` § Approval transport): whether this
//! recording serves its child one, and the address it hands the child.

#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use super::RecordArgs;

/// Now, in Unix milliseconds: a gate report's event time.
pub(super) fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

/// Whether this recording serves its child the gate link
/// (`ah_recorder::gate_link`): its recorded command is a launcher of this
/// same build, which takes the link first thing in its `main` — one the
/// caller says is a launcher (a direct launcher such as `ah claude`, which
/// records its own re-run in this process), or this executable, named by
/// its absolute path, run as `agent start` or as a launcher subcommand. A
/// command found on `PATH`, or one that only looks like `ah`, is not served:
/// what runs might be another build, which would not take the link and
/// leave its address to the agent. An adopted recording (a runner handover)
/// is served too: its child is a fresh launcher started from the resume
/// command.
#[cfg(unix)]
fn records_launcher(args: &RecordArgs) -> bool {
    if args.launcher_child {
        return true;
    }
    let command = Path::new(&args.command);
    let same_build = command.is_absolute()
        && match (
            command.canonicalize().ok(),
            std::env::current_exe().ok().and_then(|exe| exe.canonicalize().ok()),
        ) {
            (Some(command), Some(own)) => command == own,
            _ => false,
        };
    let launcher_argv = (args.args.first().map(String::as_str) == Some("agent")
        && args.args.get(1).map(String::as_str) == Some("start"))
        || args.args.first().is_some_and(|subcommand| {
            super::CAPTURE_LAUNCHER_SUBCOMMANDS.contains(&subcommand.as_str())
        });
    same_build && launcher_argv
}

/// Serve the gate link on `server` when this recording's child is a launcher
/// ([`records_launcher`]), taken only by the launcher at `depth` under the PTY
/// child whose pid `pty_child` holds once spawned: the variable that hands the
/// child its address, or `None` (logged when serving failed).
#[cfg(unix)]
pub(super) fn link_env(
    server: &ah_recorder::ipc::IpcServer,
    args: &RecordArgs,
    depth: ah_recorder::gate_link::LauncherDepth,
    pty_child: &Arc<std::sync::atomic::AtomicU32>,
) -> Option<(String, String)> {
    if !records_launcher(args) {
        return None;
    }
    let session_id = args.session_id.as_deref().unwrap_or_default();
    match server.serve_gate_link(session_id, Arc::clone(pty_child), depth) {
        // The sender of decisions stays with `ah_recorder::gate_link`, which
        // the control link delivers them through.
        Ok((address, _decisions)) => Some((
            ah_recorder::gate_link::GATE_LINK_SOCKET_ENV.into(),
            address.to_string_lossy().into_owned(),
        )),
        Err(error) => {
            tracing::warn!(%error, "the gate link could not be served; no gate is reported");
            None
        }
    }
}
