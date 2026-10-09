// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session watch <id>…` — follow running sessions in terminal-multiplexer
//! panes, one pane per session, in one window.
//!
//! A loop whose sessions the daemon runs headless still has a human watching
//! the terminal it was started from. `ah review` used to give that human a pane
//! per reviewer by launching each reviewer INSIDE a pane — the pane was the
//! process — which only works when the loop launches its own agents. Now the
//! daemon launches them, so a pane is a viewer instead: it follows the session
//! with `ah session logs --follow`, the same command an operator would type.
//! Watching is therefore independent of who runs the work, and available to
//! every loop, not only `ah review`.
//!
//! Panes are added to the window named `--title`, which is opened on the first
//! call and reused by the next, so a loop that launches its sessions one by one
//! still ends up with one window. Every split is followed by a rebalance, which
//! is what keeps the pane count independent of the window geometry (measured
//! on tmux 3.6a: split-then-rebalance reaches 13 panes in an 80x24 window, where
//! split-only manages 4).

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use std::path::Path;

use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection, WindowOptions};
use anyhow::Context as _;
use clap::Args;

/// `ah session watch`.
#[derive(Args, Clone, Debug)]
pub struct SessionWatchArgs {
    /// The sessions to follow, one pane each.
    #[arg(value_name = "SESSION_ID", required = true)]
    pub session_ids: Vec<String>,

    /// The window the panes go into: opened when no window has this title,
    /// reused when one does.
    #[arg(long, default_value = "ah-sessions")]
    pub title: String,

    /// The multiplexer to lay the panes out in; detected when omitted.
    #[arg(long, value_enum)]
    pub multiplexer: Option<crate::review::ReviewMultiplexer>,
}

/// The multiplexer the panes go into: the one named, else the one this
/// terminal runs in, else tmux.
pub(crate) fn watch_multiplexer(
    multiplexer: Option<&crate::review::ReviewMultiplexer>,
) -> anyhow::Result<Box<dyn Multiplexer + Send + Sync>> {
    let mux_type = if let Some(mux_type) = multiplexer.and_then(|m| m.to_core_type()) {
        mux_type
    } else {
        let terminal_envs = ah_mux::detection::detect_terminal_environments();
        match ah_tui_multiplexer::determine_multiplexer_choice(&terminal_envs) {
            ah_tui_multiplexer::MultiplexerChoice::InSupportedMultiplexer(mux_type) => mux_type,
            ah_tui_multiplexer::MultiplexerChoice::InSupportedTerminal
            | ah_tui_multiplexer::MultiplexerChoice::UnsupportedEnvironment => {
                ah_domain_types::MultiplexerType::Tmux
            }
        }
    };
    ah_tui_multiplexer::build_multiplexer(mux_type)
        .map_err(|error| anyhow::anyhow!("failed to create a multiplexer: {error}"))
}

/// The command a pane runs to follow `session_id`.
fn follow_command(session_id: &str) -> anyhow::Result<String> {
    let ah = std::env::current_exe().context("resolve this ah binary for the panes")?;
    Ok(format!(
        "{} session logs --follow {}",
        crate::review::invocation::shell_escape(&ah.to_string_lossy()),
        crate::review::invocation::shell_escape(session_id)
    ))
}

/// Add one pane per session to the `title` window of `mux`.
pub(crate) fn watch_sessions(
    mux: &(dyn Multiplexer + Send + Sync),
    title: &str,
    session_ids: &[String],
    cwd: &Path,
) -> anyhow::Result<()> {
    let existing = mux.list_windows(Some(title)).unwrap_or_default().into_iter().next();
    let mut remaining = session_ids.iter();
    let window = match existing {
        Some(window) => window,
        None => {
            let Some(first) = remaining.next() else {
                return Ok(());
            };
            let command = follow_command(first)?;
            let window = mux
                .open_window(&WindowOptions {
                    title: Some(title),
                    cwd: Some(cwd),
                    profile: None,
                    init_command: Some(&command),
                    focus: true,
                    env: None,
                })
                .with_context(|| format!("failed to open the {title} window via {}", mux.id()))?;
            println!("Watching session {first} in {} window {window}", mux.id());
            window
        }
    };
    for session_id in remaining {
        let source = mux.list_panes(&window).ok().and_then(|panes| panes.into_iter().last());
        let command = follow_command(session_id)?;
        let pane = mux
            .split_pane(
                Some(&window),
                source.as_ref(),
                SplitDirection::Auto,
                Some(50),
                &CommandOptions {
                    cwd: Some(cwd),
                    env: None,
                },
                Some(&command),
            )
            .with_context(|| format!("failed to open a pane for session {session_id}"))?;
        println!("Watching session {session_id} in {} pane {pane}", mux.id());
        // A cramped layout beats a failed one: the session runs regardless.
        if let Err(error) = mux.balance_panes(&window) {
            tracing::warn!("failed to rebalance the {title} window: {error}");
        }
    }
    Ok(())
}

/// Run `ah session watch`.
pub fn run(args: SessionWatchArgs) -> anyhow::Result<()> {
    let mux = watch_multiplexer(args.multiplexer.as_ref())?;
    let cwd = std::env::current_dir().context("read the current directory")?;
    watch_sessions(mux.as_ref(), &args.title, &args.session_ids, &cwd)
}
