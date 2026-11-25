// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server show-launcher`: show the resident launcher.
//!
//! The keybinding fallback for desktops that cannot register a global shortcut
//! (GNOME on Wayland) and for `background.quick-launch-shortcuts = false`
//! (specs/Slint-Tier1-Launcher-PRD.md, "Quick-launch mode"). It talks to the
//! Background Process's own endpoint, never to the daemon, and never starts
//! anything: with no Background Process running it fails and says so.

use ah_core::resident::launcher_control::request_show_launcher;
use anyhow::Result;
use clap::Args;

/// `ah server show-launcher`.
#[derive(Args, Debug, Clone)]
pub struct ShowLauncherArgs {}

impl ShowLauncherArgs {
    pub async fn run(self) -> Result<()> {
        let path = ah_server::paths::background_launcher_socket_path();
        request_show_launcher(&path).await?;
        Ok(())
    }
}
