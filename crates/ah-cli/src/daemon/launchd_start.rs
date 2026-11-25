// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah` CLI's part of the macOS launchd start of the daemon (DMI-AREQ1
//! decision D6). The route itself, the request file and the hand-over are
//! `ah_server::launchd_start`, shared by every process that can start the
//! daemon; this module adds what only the CLI knows: the LaunchAgent to
//! register when none is (`ah server autostart`'s recipe,
//! [`crate::daemon::modes::daemon_autostart_spec`]).

use anyhow::{Context, Result};

use ah_ipc::BoxedIpcStream;
use ah_server::client::EnsureDaemonOptions;
pub use ah_server::launchd_start::{
    LaunchdRoute, LaunchdStartRequest, launchd_request_path, predecessor_to_take_over,
    take_launchd_request,
};

/// The registration the CLI writes when no LaunchAgent is registered, on the
/// platforms and in the processes where the daemon is started by launchd;
/// `None` elsewhere (nothing is computed there).
///
/// # Errors
/// The startup service's recipe cannot be resolved.
pub fn launchd_registration_for_this_process()
-> Result<Option<ah_core::resident::autostart::AutostartSpec>> {
    if !ah_server::launchd_start::launchd_route_applies_here() {
        return Ok(None);
    }
    super::modes::daemon_autostart_spec()
        .map(Some)
        .context("resolving the Agent Harbor LaunchAgent the daemon is started from")
}

/// The launchd route of this process with the CLI's registration: `None` off
/// macOS and under the test harness.
///
/// # Errors
/// As [`launchd_registration_for_this_process`] and
/// `LaunchdRoute::for_this_process`.
pub fn launchd_route_for_this_process() -> Result<Option<LaunchdRoute>> {
    let registration = launchd_registration_for_this_process()?;
    LaunchdRoute::for_this_process(registration)
}

/// `ah_server::ensure_daemon_running` with the CLI's LaunchAgent registration
/// filled in, so a first start on macOS can register it. Every `ah` command
/// that starts the daemon goes through here.
///
/// # Errors
/// As `ah_server::ensure_daemon_running`.
pub async fn ensure_daemon_running(mut opts: EnsureDaemonOptions) -> Result<BoxedIpcStream> {
    if opts.launchd_registration.is_none() {
        opts.launchd_registration = launchd_registration_for_this_process()?;
    }
    ah_server::ensure_daemon_running(opts).await
}
