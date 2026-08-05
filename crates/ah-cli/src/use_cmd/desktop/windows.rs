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

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use anyhow::Result;
use clap::Args;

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
    pub async fn run(self) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            let app = self.app.clone();
            let mut windows = tokio::task::spawn_blocking(move || {
                super::macos_substrate::list_windows(app.as_deref())
            })
            .await??;

            if self.focused {
                windows.retain(|window| window.focused);
            }

            if let Some(workspace) = self.workspace.as_deref() {
                windows.retain(|window| {
                    window.document.as_deref().is_some_and(|doc| doc.contains(workspace))
                        || window.title.contains(workspace)
                });
            }

            if self.json {
                println!("{}", serde_json::to_string_pretty(&windows)?);
            } else if windows.is_empty() {
                println!("No matching windows found.");
            } else {
                for window in &windows {
                    let focus_marker = if window.focused { " *focused*" } else { "" };
                    let document = window
                        .document
                        .as_deref()
                        .map(|doc| format!(" [{doc}]"))
                        .unwrap_or_default();
                    println!(
                        "{}: \"{}\"{}{}",
                        window.app, window.title, document, focus_marker
                    );
                }
                println!("\n{} window(s) found.", windows.len());
            }
            return Ok(());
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
