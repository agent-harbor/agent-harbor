// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop` input as a thin client of the daemon (GA7, DMI-AREQ1).
//!
//! `specs/CLI/desktop.md` § "Daemon-mediated execution on macOS": on macOS the
//! input verbs send one request to the Agent Harbor daemon, which performs it
//! under the one grant given to Agent Harbor. This process never performs the
//! input itself, so a grant given to a terminal, to `tmux` or to this binary
//! is not needed, and a missing grant is a structured error, not a fallback.
//!
//! The test seam `AH_DESKTOP_INPUT_VIA_DAEMON=1` routes the same way on Linux.
//! Linux's own path is otherwise unchanged.
//!
//! When an agent runs this command inside its sandbox, the daemon classifies
//! the caller as sandboxed. The launcher passes the capability it was minted
//! in `AH_DESKTOP_CAPABILITY` and the session in `AH_SESSION_ID`.

use ah_core::desktop_input::{CODE_GRANT_MISSING, DesktopOp};
use anyhow::{Context, Result, anyhow, bail};
use clap::Args;

/// Set to `1` to route the input verbs through the daemon on any platform.
const INPUT_VIA_DAEMON_ENV: &str = "AH_DESKTOP_INPUT_VIA_DAEMON";
/// The capability a sandboxed caller presents (minted for its session).
const CAPABILITY_ENV: &str = "AH_DESKTOP_CAPABILITY";
/// The session a sandboxed caller acts for. A user's own call has none, and
/// it is labelled `local`, as the local-session reports already do.
const SESSION_ENV: &str = "AH_SESSION_ID";

/// Whether this process sends the input verbs to the daemon: always on macOS,
/// and elsewhere only when `AH_DESKTOP_INPUT_VIA_DAEMON=1`.
pub fn routed() -> bool {
    cfg!(target_os = "macos") || std::env::var(INPUT_VIA_DAEMON_ENV).is_ok_and(|v| v == "1")
}

/// Send `op` to the daemon and return the message it answers with.
///
/// The daemon is started if it is not running (the usual auto-start). A
/// refusal is an error whose text is the daemon's message, so a missing grant
/// names the one-step fix. An unreachable daemon is an error too: nothing is
/// performed in this process.
pub async fn perform(op: DesktopOp) -> Result<String> {
    let options = crate::rest_cli::strict_local_daemon_ensure_options()?;
    let mut stream = ah_server::ensure_daemon_running(options)
        .await
        .context("the Agent Harbor daemon is not reachable; no desktop input was performed")?;
    let session = std::env::var(SESSION_ENV)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "local".to_string());
    let capability = std::env::var(CAPABILITY_ENV).unwrap_or_default();
    let response = ah_server::rpc::client::desktop_on_stream(
        &mut stream,
        1,
        &session,
        &capability,
        &op,
    )
    .await
    .map_err(|error| {
        anyhow!("the Agent Harbor daemon did not answer the desktop request ({error}); no desktop input was performed")
    })?;
    let message = String::from_utf8_lossy(&response.message).into_owned();
    if response.ok {
        return Ok(message);
    }
    let code = String::from_utf8_lossy(&response.code).into_owned();
    if code == CODE_GRANT_MISSING {
        bail!("{message}");
    }
    bail!("{message} ({code})");
}

/// Arguments of `ah desktop stop-all` and `ah desktop resume`: the kill switch.
#[derive(Args, Clone, Debug)]
pub struct KillSwitchArgs {
    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

impl KillSwitchArgs {
    /// `ah desktop stop-all`: revoke every desktop capability and refuse input
    /// until `ah desktop resume`.
    pub async fn stop(self) -> Result<()> {
        let message = perform(DesktopOp::StopAll).await?;
        super::pointer::report_local_pointer_ok("desktop_stop_all", self.json, &message)
    }

    /// `ah desktop resume`: admit desktop input again.
    pub async fn resume(self) -> Result<()> {
        let message = perform(DesktopOp::Resume).await?;
        super::pointer::report_local_pointer_ok("desktop_resume", self.json, &message)
    }
}
