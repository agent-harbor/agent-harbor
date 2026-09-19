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
            // Computer-Use M3.c. Outside the session the enumeration is
            // dispatched into `gui/<uid>`, filters and all, and what comes back
            // is already filtered — see `macos_isolated::windows_argv` for why
            // the filters travel with the dispatch rather than being reapplied
            // here.
            let windows = match super::macos_isolated::active()? {
                Some(isolated) if !isolated.running_inside() => {
                    isolated
                        .list_windows(self.app.as_deref(), self.focused, self.workspace.as_deref())
                        .await?
                }
                _ => {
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
                    windows
                }
            };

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
