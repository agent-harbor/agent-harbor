// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent session loop with dependency injection.
//!
//! This module is the glue between the existing session viewer (vt100 playback)
//! and the new Agent Activity mock mode introduced for ACP milestone 0.5. The
//! loop is constructed from `AgentSessionDependencies`, mirroring the DI style
//! used by the dashboard. Tests and mock-agent simulations can now drive the
//! viewer without reaching into internal constructors.

use crate::session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
use crate::view::Theme;
use crate::view::agent_session_view::render_agent_session;
use crate::view::hit_test::HitTestRegistry;
use crate::view_model::agent_session_model::AgentSessionMouseAction;
use crate::view_model::agent_session_model::{AgentSessionMsg, AgentSessionViewModel};
use crate::view_model::task_execution::{AgentActivityRow, InputType};
use crate::viewer::{ViewerConfig, ViewerEventLoop, build_session_viewer_view_model};
use ah_core::TaskManager;
use crossbeam_channel as chan;
use crossterm::event::Event;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
#[cfg(test)]
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Message type for the async activity scheduler (used in tests).
#[derive(Debug)]
#[cfg(test)]
pub(crate) enum LoopMsg {
    Activity(AgentActivityRow),
}

/// Spawn an async scheduler that emits activity rows at their target timestamps (milliseconds).
/// This is used by tests. The main TUI loop uses thread-based scheduling instead.
#[cfg(test)]
pub(crate) fn spawn_activity_scheduler(
    mut activity: Vec<(u64, AgentActivityRow)>,
    tx: mpsc::UnboundedSender<LoopMsg>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let start = Instant::now();
        activity.sort_by_key(|(t, _)| *t);
        for (at_ms, row) in activity.into_iter() {
            let deadline = start + Duration::from_millis(at_ms);
            tokio::time::sleep_until(deadline).await;
            if tx.send(LoopMsg::Activity(row)).is_err() {
                break;
            }
        }
    })
}

/// Run an agent session UI (session viewer or Agent Activity mock).
pub async fn run_session_viewer(deps: AgentSessionDependencies) -> anyhow::Result<()> {
    match deps.ui_mode {
        AgentSessionUiMode::SessionViewer => {
            let vm = build_session_viewer_view_model(
                deps.recording_terminal_state.clone(),
                &deps.viewer_config,
                deps.autocomplete.clone(),
                &deps.theme,
            );
            let mut loop_state = ViewerEventLoop::new_with_config(
                vm,
                deps.viewer_config.clone(),
                deps.task_manager,
                deps.terminal_config,
                deps.theme.clone(),
            )?;
            loop_state.run().await?;
            Ok(())
        }
        AgentSessionUiMode::AgentActivity => {
            run_agent_activity_loop(
                deps.viewer_config.clone(),
                deps.task_manager,
                deps.activity_entries,
                deps.terminal_config,
                deps.settings.clone(),
                deps.autocomplete.clone(),
                deps.theme.clone(),
                deps.live_activity_rx,
                deps.prompt_tx,
                deps.show_task_entry,
            )
            .await
        }
    }
}

/// Parameters for running the Agent Activity loop on a separate thread.
/// This struct is `Send` unlike `AgentSessionDependencies` which contains `Rc`.
pub struct AgentActivityParams {
    pub viewer_config: ViewerConfig,
    pub task_manager: Arc<dyn TaskManager>,
    pub activity_entries: Vec<(u64, AgentActivityRow)>,
    pub terminal_config: crate::terminal::TerminalConfig,
    pub settings: crate::settings::Settings,
    pub autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    pub theme: Theme,
    /// Receiver for live activity rows. Uses crossbeam channel for direct integration
    /// with the blocking select loop - no bridge thread needed.
    pub live_activity_rx: Option<chan::Receiver<AgentActivityRow>>,
    pub prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    pub show_task_entry: bool,
    /// Optional sender to notify when the TUI exits.
    /// When the TUI quits (ESC pressed), it sends `()` on this channel to signal shutdown.
    pub shutdown_tx: Option<chan::Sender<()>>,
    /// Optional in-process bridge to the sudo broker's pending-request registry
    /// (M4). When the broker (armed in the same process via M3's `ArmedBroker`)
    /// escalates a privileged command it raises a `SudoApprovalRequest` and
    /// BLOCKS on `PendingRegistry::decide`; the TUI renders the approval dialog
    /// and, on a decision, calls `resolve(id, outcome)` here to unblock it.
    /// `None` when the broker is disarmed (the default) — no dialog ever shows.
    pub sudo_registry: Option<ah_sudo_broker::PendingRegistry>,
}

/// Run the Agent Activity loop. This function is designed to be called from a separate thread.
/// It creates its own tokio runtime only for the activity scheduler (timed playback).
/// The main event loop uses blocking crossbeam select for best responsiveness.
pub fn run_agent_activity_on_thread(params: AgentActivityParams) -> anyhow::Result<()> {
    run_agent_activity_loop_sync(
        params.viewer_config,
        params.task_manager,
        params.activity_entries,
        params.terminal_config,
        params.settings,
        params.autocomplete,
        params.theme,
        params.live_activity_rx,
        params.prompt_tx,
        params.show_task_entry,
        params.shutdown_tx,
        params.sudo_registry,
    )
}

/// Build a fresh Agent Activity view model using the DI-provided viewer settings.
pub fn build_agent_activity_view_model(
    viewer_config: &ViewerConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
) -> AgentSessionViewModel {
    AgentSessionViewModel::new(
        "mock-agent session",
        Vec::new(),
        viewer_config.terminal_rows.saturating_sub(4) as usize,
        settings,
        autocomplete,
        theme,
    )
}

/// Simplified loop for the Agent Activity mock UI (synchronous version).
///
/// This function uses crossbeam channels and `chan::select_biased!` like the dashboard
/// to ensure input events are prioritized over ticks and activity updates.
/// Live activity is received directly via a crossbeam channel - no bridge thread needed.
#[allow(clippy::too_many_arguments)]
fn run_agent_activity_loop_sync(
    viewer_config: ViewerConfig,
    _task_manager: Arc<dyn TaskManager>,
    activity: Vec<(u64, crate::view_model::task_execution::AgentActivityRow)>,
    terminal_config: crate::terminal::TerminalConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
    live_activity_rx: Option<chan::Receiver<crate::view_model::task_execution::AgentActivityRow>>,
    prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    show_task_entry: bool,
    shutdown_tx: Option<chan::Sender<()>>,
    sudo_registry: Option<ah_sudo_broker::PendingRegistry>,
) -> anyhow::Result<()> {
    crate::terminal::setup_terminal(terminal_config)
        .map_err(|e| anyhow::anyhow!("failed to setup terminal: {e}"))?;
    let backend = CrosstermBackend::new(std::io::stdout());
    // Wrap in ManuallyDrop to prevent ratatui's Terminal::drop() from panicking
    // when stdout/stderr are already closed (e.g. tmux pane killed during shutdown).
    // Terminal::drop() calls show_cursor() → eprintln!() on error → SIGABRT.
    let mut terminal = ManuallyDrop::new(Terminal::new(backend)?);
    let mut hit_registry: HitTestRegistry<AgentSessionMouseAction> = HitTestRegistry::new();

    let mut view_model =
        build_agent_activity_view_model(&viewer_config, settings, autocomplete, theme.clone());

    // Configure task entry visibility based on show_task_entry flag
    view_model.set_show_task_entry(show_task_entry);

    // Use crossbeam channels for the main loop (like the dashboard).
    let (tx_input, rx_input) = chan::unbounded::<Event>();

    // For activity, we either use the provided live_activity_rx or create our own
    // channel for scenario playback.
    let (tx_activity, rx_activity) = if live_activity_rx.is_some() {
        // When we have a live receiver, create a dummy sender (won't be used for live)
        // but we still need it for scenario playback
        chan::unbounded::<AgentActivityRow>()
    } else {
        chan::unbounded::<AgentActivityRow>()
    };

    // Merge the live activity receiver with scenario playback receiver
    let rx_activity = live_activity_rx.unwrap_or(rx_activity);

    // Input reader lives on a dedicated thread and sends to crossbeam channel.
    thread::spawn(move || {
        while let Ok(ev) = crossterm::event::read() {
            if tx_input.send(ev).is_err() {
                break;
            }
        }
    });

    // Scenario playback: schedule activity rows at their timestamps.
    // This runs on its own thread with its own runtime for async sleep.
    // Note: When live_activity_rx is provided, scenario playback goes to tx_activity
    // which is not connected to rx_activity, so scenario entries are effectively ignored.
    // This is intentional - live mode and scenario playback are mutually exclusive.
    if !activity.is_empty() {
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("Failed to create scheduler runtime");
            rt.block_on(async move {
                let start = Instant::now();
                let mut activity = activity;
                activity.sort_by_key(|(t, _)| *t);
                for (at_ms, row) in activity.into_iter() {
                    let deadline = start + Duration::from_millis(at_ms);
                    tokio::time::sleep_until(deadline).await;
                    if tx_activity.send(row).is_err() {
                        break;
                    }
                }
            });
        });
    }

    let mut needs_redraw = true;

    // Main event loop using blocking crossbeam select (like the dashboard).
    loop {
        // Redraw before waiting if needed
        if needs_redraw {
            needs_redraw = false;
            terminal.draw(|f| {
                render_agent_session(f, &view_model, &theme, Some(&mut hit_registry));
            })?;
        }

        chan::select_biased! {
            recv(rx_input) -> msg => {
                let event = match msg {
                    Ok(e) => e,
                    Err(_) => break,
                };

                match event {
                    Event::Key(key) => {
                        // Ignore key up events - we only want to process key down events
                        // to avoid double processing (key down and key up).
                        use crossterm::event::KeyEventKind;
                        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                            continue;
                        }

                        if let Some(msg) = view_model.handle_key_with_minor_modes(key) {
                            tracing::debug!(?msg, "agent_session_loop: received message");
                            match msg {
                                AgentSessionMsg::QuitRequested => {
                                    // Signal shutdown to the main async loop before exiting.
                                    if let Some(ref tx) = shutdown_tx {
                                        let _ = tx.send(());
                                    }
                                    crate::terminal::cleanup_terminal();
                                    return Ok(());
                                }
                                AgentSessionMsg::RedrawRequested => needs_redraw = true,
                                AgentSessionMsg::TaskEntry(op) => {
                                    tracing::info!(?op, "agent_session_loop: TaskEntry message");
                                    if let Some(tx) = prompt_tx.as_ref() {
                                        let text =
                                            view_model.task_entry().description.lines().join("\n");
                                        let text = text.trim();
                                        tracing::info!(?text, "agent_session_loop: sending prompt");
                                        if !text.is_empty() {
                                            // Create an unconfirmed user input row immediately
                                            // for optimistic UI feedback
                                            view_model.push_row(AgentActivityRow::UserInput {
                                                author: "YOU".to_string(),
                                                content: text.to_string(),
                                                input_type: InputType::Text,
                                                confirmed: false,
                                                timestamp: std::time::Instant::now(),
                                            });

                                            // Clear the task entry after submission
                                            view_model.task_entry_mut().clear();

                                            // Send the prompt to the ACP client
                                            match tx.send(text.to_string()) {
                                                Ok(()) => tracing::info!("agent_session_loop: prompt sent successfully to channel"),
                                                Err(e) => tracing::error!(?e, "agent_session_loop: failed to send prompt to channel"),
                                            }
                                        }
                                    } else {
                                        tracing::warn!("agent_session_loop: prompt_tx is None");
                                    }
                                    needs_redraw = true
                                }
                                AgentSessionMsg::ActivateControl { .. } => needs_redraw = true,
                                AgentSessionMsg::ForkAt(_) => needs_redraw = true,
                                AgentSessionMsg::SudoDecision { id, outcome } => {
                                    // Post the human decision back to the blocked
                                    // broker, unblocking the escalated invocation.
                                    if let Some(registry) = sudo_registry.as_ref() {
                                        let resolved = registry.resolve(id, outcome);
                                        tracing::info!(
                                            id,
                                            resolved,
                                            "agent_session_loop: posted sudo decision to broker"
                                        );
                                    } else {
                                        tracing::warn!(
                                            id,
                                            "agent_session_loop: sudo decision with no broker registry"
                                        );
                                    }
                                    needs_redraw = true;
                                }
                            }
                        }
                    }
                    Event::Mouse(mouse) => {
                        if let Some(hit) = hit_registry.hit_test(mouse.column, mouse.row) {
                            if let Some(msg) = view_model.handle_mouse_action(hit.action) {
                                match msg {
                                    AgentSessionMsg::QuitRequested => {
                                        // Signal shutdown to the main async loop before exiting.
                                        if let Some(ref tx) = shutdown_tx {
                                            let _ = tx.send(());
                                        }
                                        crate::terminal::cleanup_terminal();
                                        return Ok(());
                                    }
                                    _ => needs_redraw = true,
                                }
                            }
                        }
                    }
                    Event::Resize(_width, _height) => {
                        let _ = terminal.autoresize();
                        needs_redraw = true;
                    }
                    _ => {}
                }
            }

            recv(rx_activity) -> msg => {
                match msg {
                    Ok(row) => {
                        view_model.push_row(row);
                        needs_redraw = true;
                    }
                    Err(_) => {
                        // Activity channel closed, but we can continue
                        // processing input until user quits
                    }
                }
            }
        }
    }

    crate::terminal::cleanup_terminal();
    Ok(())
}

/// Simplified loop for the Agent Activity mock UI (async version for AgentSessionDependencies).
///
/// This version is kept for compatibility with the existing `run_session_viewer` function
/// which uses `AgentSessionDependencies` containing tokio mpsc channels.
#[allow(clippy::too_many_arguments)]
async fn run_agent_activity_loop(
    viewer_config: ViewerConfig,
    task_manager: Arc<dyn TaskManager>,
    activity: Vec<(u64, crate::view_model::task_execution::AgentActivityRow)>,
    terminal_config: crate::terminal::TerminalConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
    live_activity_rx: Option<
        tokio::sync::mpsc::UnboundedReceiver<crate::view_model::task_execution::AgentActivityRow>,
    >,
    prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    show_task_entry: bool,
) -> anyhow::Result<()> {
    // Convert tokio mpsc to crossbeam channel via a bridge thread if needed
    let crossbeam_rx = if let Some(rx_live) = live_activity_rx {
        let (tx, rx) = chan::unbounded::<AgentActivityRow>();
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to create live bridge runtime");
            rt.block_on(async move {
                let mut rx = rx_live;
                while let Some(row) = rx.recv().await {
                    if tx.send(row).is_err() {
                        break;
                    }
                }
            });
        });
        Some(rx)
    } else {
        None
    };

    // Delegate to the sync version (no shutdown_tx for async version - it's not used)
    tokio::task::spawn_blocking(move || {
        run_agent_activity_loop_sync(
            viewer_config,
            task_manager,
            activity,
            terminal_config,
            settings,
            autocomplete,
            theme,
            crossbeam_rx,
            prompt_tx,
            show_task_entry,
            None, // No shutdown_tx for async version
            None, // No sudo broker bridge for the async wrapper
        )
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time;

    /// Verifies activity scheduler delivers events at correct times in order.
    #[tokio::test(start_paused = true)]
    async fn activity_scheduler_respects_timestamps_and_order() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _handle = spawn_activity_scheduler(
            vec![
                (
                    30,
                    AgentActivityRow::AgentThought {
                        thought: "late".into(),
                    },
                ),
                (
                    10,
                    AgentActivityRow::AgentThought {
                        thought: "early".into(),
                    },
                ),
            ],
            tx,
        );

        // Before first deadline, no messages.
        time::advance(Duration::from_millis(9)).await;
        assert!(rx.try_recv().is_err(), "no activity before first deadline");

        // After 10ms we should receive the first (earliest) row.
        time::advance(Duration::from_millis(2)).await;
        let first = rx.recv().await.expect("first activity");
        match first {
            LoopMsg::Activity(AgentActivityRow::AgentThought { thought }) => {
                assert_eq!(thought, "early");
            }
            other => panic!("unexpected message: {other:?}"),
        }

        // Advance to 30ms to receive the second row.
        time::advance(Duration::from_millis(20)).await;
        let second = rx.recv().await.expect("second activity");
        match second {
            LoopMsg::Activity(AgentActivityRow::AgentThought { thought }) => {
                assert_eq!(thought, "late");
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }
}
