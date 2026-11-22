// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop focus-window <WINDOW_ID>`: bring a window to the front (M11).
//!
//! The raise is performed by the daemon, which holds the Accessibility grant
//! (DMI-AREQ1), so it is routed the same way as the other input verbs. The
//! window id is the `windowId` that `ah desktop windows --json` reports. The
//! daemon answers `backend-unavailable` where the raise is not built yet, and
//! the refusal is printed as it is.

use anyhow::{Result, bail};
use clap::Args;

use ah_core::desktop_input::DesktopOp;

use super::daemon_input;

#[derive(Args, Clone, Debug)]
pub struct FocusWindowArgs {
    /// The window id the window listing reports (`windowId`)
    pub window_id: String,

    /// The application that owns the window, when known
    #[arg(long)]
    pub app: Option<String>,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

impl FocusWindowArgs {
    pub async fn run(self) -> Result<()> {
        if self.window_id.trim().is_empty() {
            bail!(
                "the window id must not be empty; list the windows with `ah desktop windows --json`"
            );
        }
        if !daemon_input::routed() {
            bail!(
                "`ah desktop focus-window` raises the window through the Agent Harbor daemon, \
                 which holds the Accessibility grant; on this platform set \
                 AH_DESKTOP_INPUT_VIA_DAEMON=1"
            );
        }
        let message = daemon_input::perform(DesktopOp::FocusWindow {
            window_id: self.window_id,
            app: self.app,
        })
        .await?;
        // The same result shape as the other daemon-routed input verbs.
        super::actions::report_local_ok("desktop_focus_window", self.json, &message)
    }
}
