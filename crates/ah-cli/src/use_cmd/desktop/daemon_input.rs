// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop` verbs as a thin client of the daemon (GA7, DMI-AREQ1).
//!
//! `specs/CLI/desktop.md` § "Daemon-mediated execution on macOS": on macOS the
//! desktop verbs (input, accessibility and capture) send one request to the
//! Agent Harbor daemon, which performs it under the one grant given to Agent
//! Harbor. This process never performs the OS call itself, so a grant given to
//! a terminal, to `tmux` or to this binary is not needed, and a missing grant is
//! a structured error, not a fallback.
//!
//! The test seam `AH_DESKTOP_INPUT_VIA_DAEMON=1` routes the same way on Linux.
//! Linux's own path is otherwise unchanged.
//!
//! When an agent runs this command inside its sandbox, the daemon classifies
//! the caller as sandboxed. The launcher passes the capability it was minted
//! in `AH_DESKTOP_CAPABILITY` and the session in `AH_SESSION_ID`.

use ah_core::desktop_input::{CODE_GRANT_MISSING, DesktopOp, DesktopOutput, Target, TreeVerb};
use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::{Context, Result, anyhow, bail};
use clap::Args;

/// The accessibility tree the tree-family verbs read: `tree`, and the tree
/// that `find`, `element`, `text` and `wait` filter in the CLI.
///
/// Order, as in `provider::fetch_tree`: a GuiAssert binding is never routed (it
/// has its own path), a mock session answers in this process (it touches no
/// desktop), and otherwise the read is one daemon request on macOS or under the
/// routing seam. Nothing here calls an OS API.
pub(crate) async fn fetch_tree(
    verb: TreeVerb,
    session: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
    max_depth: u32,
) -> Result<AccessibilityNode> {
    if super::substrate::binding()?.is_none() {
        if let Some(tree) = super::session::mock_tree_if_mock_session(session, endpoint).await? {
            return Ok(tree);
        }
        if routed() {
            let op = DesktopOp::Tree {
                verb,
                target: Target {
                    session: session.map(str::to_string),
                    force_new,
                    endpoint: endpoint.to_string(),
                },
                app: app.map(str::to_string),
                max_depth,
            };
            return perform_data(op, "the accessibility tree").await;
        }
    }
    super::provider::fetch_tree(session, force_new, endpoint, app, max_depth).await
}

/// Set to `1` to route the desktop verbs through the daemon on any platform.
const INPUT_VIA_DAEMON_ENV: &str = "AH_DESKTOP_INPUT_VIA_DAEMON";
/// The capability a sandboxed caller presents (minted for its session).
const CAPABILITY_ENV: &str = "AH_DESKTOP_CAPABILITY";
/// The session a sandboxed caller acts for. A user's own call has none, and
/// it is labelled `local`, as the local-session reports already do.
const SESSION_ENV: &str = "AH_SESSION_ID";

/// Whether this process sends the desktop verbs to the daemon: always on macOS,
/// and elsewhere only when `AH_DESKTOP_INPUT_VIA_DAEMON=1`.
pub fn routed() -> bool {
    cfg!(target_os = "macos") || std::env::var(INPUT_VIA_DAEMON_ENV).is_ok_and(|v| v == "1")
}

/// Send `op` to the daemon and return what it answers: its line and, for a
/// verb that reads, its data.
///
/// The daemon is started if it is not running (the usual auto-start). A
/// refusal is an error whose text is the daemon's message, so a missing grant
/// names the one-step fix. An unreachable daemon is an error too: nothing is
/// performed in this process.
pub async fn perform_output(op: DesktopOp) -> Result<DesktopOutput> {
    let options = crate::rest_cli::strict_local_daemon_ensure_options()?;
    let session = std::env::var(SESSION_ENV)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "local".to_string());
    let capability = std::env::var(CAPABILITY_ENV).unwrap_or_default();
    // A daemon launchd did not start answers with the hand-over retry hint
    // and asks launchd for a successor; this waits for it and sends again,
    // without running `launchctl` here (DMI-AREQ1 decision D6), so it also
    // works from inside an agent's sandbox.
    let response = ah_server::launchd_start::desktop_request_with_handover(
        &options,
        crate::daemon::launchd_start::ensure_daemon_running,
        &session,
        &capability,
        &op,
    )
    .await
    .map_err(|error| anyhow!("{error:#}; no desktop input was performed"))?;
    let message = String::from_utf8_lossy(&response.message).into_owned();
    if response.ok {
        // A read's data arrives as JSON. A reply that cannot be decoded is
        // reported, not treated as an empty result.
        let data = if response.result_json.is_empty() {
            None
        } else {
            Some(
                serde_json::from_slice(&response.result_json)
                    .context("the Agent Harbor daemon's answer does not decode as JSON")?,
            )
        };
        return Ok(DesktopOutput { message, data });
    }
    let code = String::from_utf8_lossy(&response.code).into_owned();
    if code == CODE_GRANT_MISSING {
        bail!("{message}");
    }
    bail!("{message} ({code})");
}

/// Send `op` to the daemon and return the line it answers with.
pub async fn perform(op: DesktopOp) -> Result<String> {
    Ok(perform_output(op).await?.message)
}

/// Send `op` to the daemon and decode the data it answers with as `T`. A
/// daemon that answers a read without its data is an error, because the CLI
/// would otherwise print an empty result as though the read had found nothing.
pub async fn perform_data<T: serde::de::DeserializeOwned>(op: DesktopOp, what: &str) -> Result<T> {
    let output = perform_output(op).await?;
    let data = output.data.with_context(|| {
        format!("the Agent Harbor daemon answered {what} without its data; nothing was read")
    })?;
    serde_json::from_value(data)
        .with_context(|| format!("the Agent Harbor daemon's {what} does not decode"))
}

/// The absolute form of an output path, resolved against the caller's working
/// directory. The daemon's working directory is not the caller's, so a routed
/// output path is made absolute before it is sent.
pub fn absolute_output_path(path: &std::path::Path) -> Result<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("the working directory is not known")?
            .join(path)
    };
    Ok(absolute.to_string_lossy().into_owned())
}

/// Arguments of `ah desktop stop-all` and `ah desktop resume`: the kill switch.
#[derive(Args, Clone, Debug)]
pub struct KillSwitchArgs {
    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// The kill switch's answer from both of its halves: the local stop of the
/// login-session desktops and the daemon's revocation. Neither outcome is
/// dropped: a failure of either is an error that also reports the other.
fn kill_switch_outcome(local: Result<Vec<String>>, daemon: Result<String>) -> Result<String> {
    let stopped_note = |stopped: &[String]| {
        if stopped.is_empty() {
            String::new()
        } else {
            format!(
                "; stopped desktop session(s) driving your login session: {}",
                stopped.join(", ")
            )
        }
    };
    match (local, daemon) {
        (Ok(stopped), Ok(mut message)) => {
            message.push_str(&stopped_note(&stopped));
            Ok(message)
        }
        (Ok(stopped), Err(daemon)) => Err(daemon.context(format!(
            "the daemon did not confirm the revocation{}",
            stopped_note(&stopped)
        ))),
        (Err(local), Ok(message)) => Err(local.context(format!(
            "the daemon revoked desktop input ({message}), but stopping the desktop \
             sessions that drive your login session failed"
        ))),
        (Err(local), Err(daemon)) => Err(local.context(format!(
            "the daemon did not confirm the revocation ({daemon:#}), and stopping the \
             desktop sessions that drive your login session failed"
        ))),
    }
}

impl KillSwitchArgs {
    /// `ah desktop stop-all`: revoke every desktop capability and refuse input
    /// until `ah desktop resume`.
    ///
    /// It also ends every desktop session that drives the operator's own
    /// login session (SEC-498): their automation servers would otherwise keep
    /// accepting input that the daemon no longer performs. That half needs no
    /// daemon, so it happens even when the daemon cannot be reached. The two
    /// run at the same time: stopping a server can wait several seconds
    /// (SEC-764), and the revocation must not wait for it.
    pub async fn stop(self) -> Result<()> {
        let local = tokio::task::spawn_blocking(super::session::stop_real_session_desktops);
        let daemon = perform(DesktopOp::StopAll).await;
        let local = local.await.unwrap_or_else(|error| {
            Err(anyhow!(
                "stopping the login-session desktops failed: {error}"
            ))
        });
        let message = kill_switch_outcome(local, daemon)?;
        super::pointer::report_local_pointer_ok("desktop_stop_all", self.json, &message)
    }

    /// `ah desktop resume`: admit desktop input again.
    pub async fn resume(self) -> Result<()> {
        let message = perform(DesktopOp::Resume).await?;
        super::pointer::report_local_pointer_ok("desktop_resume", self.json, &message)
    }
}

#[cfg(test)]
mod kill_switch_tests {
    use super::*;

    /// SEC-764: the kill switch reports both halves; a failed local stop
    /// never hides the daemon's revocation, nor the other way round.
    #[test]
    fn the_kill_switch_reports_both_outcomes() {
        let ok = kill_switch_outcome(Ok(vec!["d-1".into()]), Ok("revoked".into())).unwrap();
        assert!(ok.contains("revoked") && ok.contains("d-1"), "{ok}");

        let local_failed =
            kill_switch_outcome(Err(anyhow!("host wedged")), Ok("revoked".into())).unwrap_err();
        let text = format!("{local_failed:#}");
        assert!(
            text.contains("revoked") && text.contains("host wedged"),
            "{text}"
        );

        let daemon_failed =
            kill_switch_outcome(Ok(vec!["d-1".into()]), Err(anyhow!("no daemon"))).unwrap_err();
        let text = format!("{daemon_failed:#}");
        assert!(text.contains("no daemon") && text.contains("d-1"), "{text}");

        let both = kill_switch_outcome(Err(anyhow!("host wedged")), Err(anyhow!("no daemon")))
            .unwrap_err();
        let text = format!("{both:#}");
        assert!(
            text.contains("no daemon") && text.contains("host wedged"),
            "{text}"
        );
    }
}
