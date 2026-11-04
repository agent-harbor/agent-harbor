// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop windows` — list top-level windows and their workspace identity.
//!
//! GUI-class agent launchers (Cursor, Antigravity) must prove that the window
//! they are about to type into belongs to the branch workspace before they
//! deliver a prompt. Answering that from a full accessibility-tree walk is both
//! slow and ambiguous, so this verb exposes the window list directly: title,
//! `AXDocument`, focus state, and bounds.
//!
//! Titles alone are not sufficient for verification — two branches of the same
//! repository produce windows with identical basenames — which is why
//! `document` is surfaced alongside.
//!
//! # Why this verb is routed through the isolated session (M3.c)
//!
//! Window enumeration goes through `AXUIElement`, which TCC gates on the
//! *responsible process*. On the managed executor image a caller arriving over
//! SSH is attributed to `sshd`, whose blanket grants the image deliberately
//! revokes (M0.d), so running the read in the caller's context there answers
//! for a context that holds no grant rather than for the isolated session the
//! caller asked about. So when the isolated backend is selected, the read is
//! dispatched into `gui/<uid>` exactly as `tree` and the captures are, and the
//! listing is re-parsed through [`WindowInfo`] at the boundary.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use ah_core::desktop_input::DesktopOp;
use anyhow::Result;
use clap::Args;

use ah_domain_types::desktop_protocol::WindowInfo;

#[derive(Args, Clone, Debug)]
pub struct WindowsArgs {
    /// Restrict the listing to one application
    #[arg(long)]
    pub app: Option<String>,

    /// Only list the focused window
    #[arg(long)]
    pub focused: bool,

    /// Only list windows whose document or title contains this path
    #[arg(long)]
    pub workspace: Option<String>,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

impl WindowsArgs {
    /// Print the listing in the verb's two formats. Shared by the direct and
    /// the daemon-routed paths, so both print the same text.
    fn print(&self, windows: &[WindowInfo]) -> Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(windows)?);
        } else if windows.is_empty() {
            println!("No matching windows found.");
        } else {
            for window in windows {
                let focus_marker = if window.focused { " *focused*" } else { "" };
                let document =
                    window.document.as_deref().map(|doc| format!(" [{doc}]")).unwrap_or_default();
                println!(
                    "{}: \"{}\"{}{}",
                    window.app, window.title, document, focus_marker
                );
            }
            println!("\n{} window(s) found.", windows.len());
        }
        Ok(())
    }

    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_windows(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon enumerates the windows under its own grant.
        if super::daemon_input::routed() {
            let windows: Vec<WindowInfo> = super::daemon_input::perform_data(
                DesktopOp::Windows {
                    app: self.app.clone(),
                    focused: self.focused,
                    workspace: self.workspace.clone(),
                },
                "the window list",
            )
            .await?;
            return self.print(&windows);
        }
        #[cfg(target_os = "macos")]
        {
            // Computer-Use M3.c. The routing lives in `provider.rs`, not here:
            // the MCP server's `desktop_windows` tool must reach the same code
            // path this verb does, or "the CLI and the MCP server agree" would
            // be a statement about two implementations kept in step by hand.
            // Outside the session the enumeration is dispatched into
            // `gui/<uid>`, filters and all — see `macos_isolated::windows_argv`
            // for why the filters travel with the dispatch rather than being
            // reapplied on the way back.
            let windows = super::provider::list_windows(
                self.app.as_deref(),
                self.focused,
                self.workspace.as_deref(),
            )
            .await?;
            return self.print(&windows);
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self;
            anyhow::bail!(
                "`ah desktop windows` is implemented for macOS; on Linux use \
                 `ah desktop find --role frame` against the session's accessibility tree"
            )
        }
    }
}
