// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dashboard Loop - Main application event loop and rendering
//!
//! This module contains the main event loop and rendering logic for the TUI dashboard.
//! It handles user input, updates the view model, and renders the UI.
//! Dependencies are injected, making this module independent of specific service implementations.

use crossbeam_channel as chan;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    mem::ManuallyDrop,
    sync::Arc,
    sync::Mutex,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use tracing::{debug, error, warn};

use crate::{
    Theme, ViewCache, terminal,
    view::{self, HitTestRegistry, TuiDependencies, header, modals},
    view_model::{MouseAction, Msg as ViewModelMsg, ViewModel, input::InputState},
};

#[derive(Clone)]
struct AutomationTarget {
    id: String,
    rect: ratatui::layout::Rect,
    action: MouseAction,
}

#[derive(Clone)]
struct AutomationSnapshot {
    inspect: serde_json::Value,
    targets: Vec<AutomationTarget>,
}

impl Default for AutomationSnapshot {
    fn default() -> Self {
        Self {
            inspect: serde_json::json!({
                "attached": true,
                "route": "control_socket",
                "dashboard": {
                    "targets": [],
                },
            }),
            targets: Vec::new(),
        }
    }
}

const CONTROL_ACTION_TIMEOUT: Duration = Duration::from_secs(2);

/// Run the dashboard application with injected dependencies
pub async fn run_dashboard(deps: TuiDependencies) -> Result<(), Box<dyn std::error::Error>> {
    // Install signal handler for graceful shutdown
    let running = Arc::new(AtomicBool::new(true));

    // Track input state for key event preprocessing
    let mut input_state = InputState::new();

    // Setup terminal with signal handlers.
    // Use the caller-provided config if any (e.g. minimal config for PTY tests),
    // otherwise fall back to the full default config.
    let base_config = deps.terminal_config.unwrap_or_default();
    terminal::setup_terminal(base_config.with_running_flag(running.clone()))?;
    // Wrap in ManuallyDrop to prevent ratatui's Terminal::drop() from panicking.
    // Terminal::drop() calls show_cursor() which fails when stdout is closed,
    // then eprintln!() panics because stderr is also closed (SIGABRT).
    // We handle terminal restoration ourselves via cleanup_terminal().
    let mut terminal = ManuallyDrop::new(Terminal::new(CrosstermBackend::new(std::io::stdout()))?);

    // Initialize MVVM components with injected dependencies
    let (tx_ui, rx_ui) = chan::unbounded::<ViewModelMsg>();

    // Clone the task manager Arc before passing it to the ViewModel so we can
    // also hand it to the control socket server for CLI-to-TUI communication.
    let task_manager_for_control = deps.task_manager.clone();
    let automation_snapshot = Arc::new(Mutex::new(AutomationSnapshot::default()));
    let dashboard_bridge =
        build_dashboard_control_bridge(automation_snapshot.clone(), tx_ui.clone());

    let tui_config = deps.tui_config.clone();
    let mut view_model = ViewModel::new_with_background_loading_and_current_repo(
        deps.workspace_files,
        deps.workspace_workflows,
        deps.workspace_terms,
        deps.task_manager,
        deps.repositories_enumerator,
        deps.branches_enumerator,
        deps.agents_enumerator,
        deps.settings,
        tui_config.clone(),
        deps.current_repository,
        tx_ui.clone(),
    );

    // Start background loading of workspace data
    view_model.start_background_loading();

    // Test-only hook for real tmux-client integration coverage: seed the
    // dashboard into the same suspended post-handoff state that users return
    // to after focusing a task pane. This lets the tmux E2E tests cover the
    // real F1-return and first-mouse-click path without relying on additional
    // dashboard navigation setup in the mock dashboard binary.
    if std::env::var_os("AH_TUI_TEST_SUSPEND_DASHBOARD_HANDOFF").is_some() {
        view_model.set_dashboard_mouse_handoff_suspended(true);
        view_model.status_bar.status_message =
            Some("Focused task pane • draft mouse actions suspended (F2 to re-enable)".to_string());
        view_model.needs_redraw = true;
    }

    // Spawn the control socket server so the CLI can communicate with this
    // running TUI instance. The server shares the same TaskManager as the
    // ViewModel and sends a refresh notification through `tx_ui` (via a
    // dedicated bridge channel) when mutating operations occur.
    let (refresh_tx, refresh_rx) = crossbeam_channel::unbounded::<()>();
    let (_control_handle, _control_path) = ah_core::control_socket::spawn_control_server(
        ah_core::control_socket::ControlServerConfig {
            task_manager: task_manager_for_control,
            refresh_tx: Some(refresh_tx),
            dashboard_bridge: Some(dashboard_bridge),
        },
    );
    // Bridge: convert refresh notifications into ViewModelMsg::Tick so the
    // dashboard redraws after external state changes.
    let tx_ui_refresh = tx_ui.clone();
    std::thread::spawn(move || {
        while refresh_rx.recv().is_ok() {
            let _ = tx_ui_refresh.send(ViewModelMsg::Tick);
        }
    });

    // Initialize view cache with image rendering components
    let theme = Theme::from_tui_config(&tui_config).unwrap_or_else(|err| {
        warn!("Failed to load TUI theme from config: {err}");
        Theme::default()
    });
    let (picker, logo_protocol) = header::initialize_logo_rendering(theme.bg);
    let mut view_cache = ViewCache::new();
    view_cache.picker = picker;
    view_cache.logo_protocol = logo_protocol;
    let mut hit_registry: HitTestRegistry<MouseAction> = HitTestRegistry::new();
    let mut applied_mouse_capture = terminal::mouse_capture_enabled();
    // Treat the initial observed client count as "not yet applied" so the very
    // first attached dashboard client also receives a fresh mouse-capture
    // enable on the next tick. Named dashboards started via `ah tui --name`
    // often begin with an already-attached tmux client, so initializing this to
    // the live count would skip the first reapply entirely and leave the
    // dashboard's first real mouse click inert.
    let mut current_tmux_pane_client_count = 0;
    let mut startup_mouse_capture_reapply_ticks_remaining = 300usize;

    // Load initial tasks to populate the UI
    view_model.load_initial_tasks().await?;
    if let Err(error) = sync_mouse_capture_setting(
        &mut applied_mouse_capture,
        view_model.settings.mouse_enabled(),
    ) {
        error!("Failed to apply initial mouse capture setting: {}", error);
    }

    refresh_ui(
        &mut view_model,
        &mut terminal,
        &mut view_cache,
        &mut hit_registry,
        &theme,
        &automation_snapshot,
    )?;

    // Clean up any orphaned tmux windows/sessions from previously crashed dashboard processes.
    // This is idempotent — if nothing is orphaned the calls are harmless no-ops.
    ViewModel::best_effort_kill_all_ah_tmux_windows();
    ViewModel::best_effort_kill_all_ah_tmux_sessions();

    // Create channels for event handling
    let (tx_ev, rx_ev) = chan::unbounded::<Event>();

    // Use coalescing tick channel that never builds a backlog
    let rx_tick = chan::tick(Duration::from_millis(16));

    // Event reader thread: reads crossterm events from the terminal and forwards
    // them to the main loop via the `tx_ev` channel.
    //
    // NOTE: crossterm::event::read() hangs in PTY environments (all backends tested:
    // mio, use-dev-tty, EventStream). Raw libc::poll/read on fd 0 works, but crossterm's
    // internal event source initialization blocks. Tests that require keyboard/mouse
    // input in a PTY are #[ignore]d until this is resolved.
    thread::spawn(move || {
        while let Ok(ev) = crossterm::event::read() {
            if tx_ev.send(ev).is_err() {
                break;
            }
        }
    });

    // Main event loop
    loop {
        // Check if we should exit due to interrupt signal
        if !running.load(Ordering::SeqCst) {
            break;
        }

        // Use biased select to prefer input events over ticks
        chan::select_biased! {
            recv(rx_ui) -> msg => {
                let msg = match msg {
                    Ok(m) => m,
                    Err(_) => break,
                };

                let control_reply = match &msg {
                    ViewModelMsg::ControlKeyInput { reply, .. }
                    | ViewModelMsg::ControlMouseClick { reply, .. }
                    | ViewModelMsg::ControlSetDraftText { reply, .. }
                    | ViewModelMsg::ControlSetDraftAgents { reply, .. }
                    | ViewModelMsg::ControlResetDrafts { reply, .. } => Some(reply.clone()),
                    _ => None,
                };

                let update_result = view_model.update(msg);
                if let Err(ref error) = update_result {
                    error!("Error handling UI message: {}", error);
                }
                if let Err(error) = sync_mouse_capture_setting(
                    &mut applied_mouse_capture,
                    view_model.settings.mouse_enabled(),
                ) {
                    error!("Failed to sync mouse capture setting: {}", error);
                }

                if view_model.take_exit_request() {
                    break;
                }

                let refresh_result = refresh_ui(
                    &mut view_model,
                    &mut terminal,
                    &mut view_cache,
                    &mut hit_registry,
                    &theme,
                    &automation_snapshot,
                );

                if let Some(reply) = control_reply {
                    let ack = update_result.and(refresh_result.as_ref().map(|_| ()).map_err(|err| err.to_string()));
                    let _ = reply.send(ack);
                }

                refresh_result?;
            }
            recv(rx_ev) -> msg => {
                let event = match msg {
                    Ok(e) => e,
                    Err(_) => break,
                };

                match event {
                    Event::Key(key) => {
                        // Update input state tracking
                        input_state.update(&key);

                        // Auto-clear mouse handoff suspension when we receive any key event.
                        // The suspension is set when the user focuses an agent tmux pane (F1
                        // sends a tmux `run-shell` binding that doesn't generate crossterm
                        // events). Receiving a key event here means the user has returned to
                        // the dashboard — clear immediately so buttons are clickable again.
                        if view_model.is_dashboard_mouse_handoff_suspended() {
                            view_model.clear_dashboard_mouse_handoff_suspension();
                            if let Err(err) = reapply_mouse_capture_setting(
                                &mut applied_mouse_capture,
                                view_model.settings.mouse_enabled(),
                            ) {
                                error!("Failed to re-enable mouse capture after key event: {err}");
                            }
                        }

                        // Preprocess key event to handle SHIFT+ENTER -> CTRL+J translation
                        let processed_key = input_state.preprocess_key_event(key);

                        debug!(
                            original_key_code = ?key.code,
                            original_modifiers = ?key.modifiers,
                            processed_key_code = ?processed_key.code,
                            processed_modifiers = ?processed_key.modifiers,
                            key_kind = ?processed_key.kind,
                            focus_element = ?view_model.focus_element,
                            "Key event received in dashboard"
                        );

                        if matches!(processed_key.code, KeyCode::F(2)) {
                            if view_model.is_dashboard_mouse_handoff_suspended() {
                                view_model.clear_dashboard_mouse_handoff_suspension();
                                // Immediately re-enable crossterm mouse capture (clear sets
                                // mouse_enabled = true; apply it now so the user doesn't have
                                // to wait for the next tick).
                                if let Err(err) = reapply_mouse_capture_setting(
                                    &mut applied_mouse_capture,
                                    view_model.settings.mouse_enabled(),
                                ) {
                                    error!("Failed to re-enable mouse capture after handoff clear: {err}");
                                }
                                view_model.status_bar.error_message = None;
                                view_model.status_bar.status_message =
                                    Some("Mouse capture re-enabled".to_string());
                                view_model.needs_redraw = true;
                                refresh_ui(
                                    &mut view_model,
                                    &mut terminal,
                                    &mut view_cache,
                                    &mut hit_registry,
                                    &theme,
                                    &automation_snapshot,
                                )?;
                                continue;
                            }

                            let enabled = !view_model.settings.mouse_enabled();
                            view_model.settings.mouse_enabled = Some(enabled);
                            if let Err(err) =
                                sync_mouse_capture_setting(&mut applied_mouse_capture, enabled)
                            {
                                error!("Failed to toggle mouse capture: {err}");
                            }
                            view_model.status_bar.error_message = None;
                            view_model.status_bar.status_message = Some(if enabled {
                                "Mouse capture enabled".to_string()
                            } else {
                                "Mouse capture disabled (tmux scroll/select enabled)".to_string()
                            });
                            view_model.needs_redraw = true;
                            refresh_ui(
                                &mut view_model,
                                &mut terminal,
                                &mut view_cache,
                                &mut hit_registry,
                                &theme,
                                &automation_snapshot,
                            )?;
                            continue;
                        }

                        if let Err(error) = view_model.update(ViewModelMsg::Key(processed_key)) {
                            error!("Error handling key event: {}", error);
                        }
                        if let Err(error) = sync_mouse_capture_setting(
                            &mut applied_mouse_capture,
                            view_model.settings.mouse_enabled(),
                        ) {
                            error!("Failed to sync mouse capture setting: {}", error);
                        }

                        if view_model.take_exit_request() {
                            break;
                        }

                        refresh_ui(
                            &mut view_model,
                            &mut terminal,
                            &mut view_cache,
                            &mut hit_registry,
                            &theme,
                            &automation_snapshot,
                        )?;
                    }
                    Event::Mouse(mouse_event) => {
                        // If we just returned from an agent pane, clear handoff immediately so
                        // the very first click (including modal buttons) is honored.
                        let mut mouse_enabled = view_model.settings.mouse_enabled();
                        let mut handoff_suspended = view_model.is_dashboard_mouse_handoff_suspended();
                        // If we just returned from an agent pane (handoff_suspended=true), the
                        // first mouse event should re-enable dashboard mouse capture so clicks
                        // work immediately (no keyboard action required).
                        if handoff_suspended
                            && view_model.clear_dashboard_mouse_handoff_suspension()
                        {
                            if let Err(err) = reapply_mouse_capture_setting(
                                &mut applied_mouse_capture,
                                view_model.settings.mouse_enabled(),
                            ) {
                                error!("Failed to re-enable mouse capture after focus return: {err}");
                            }
                            mouse_enabled = view_model.settings.mouse_enabled();
                            handoff_suspended = false;
                        }
                        let mut handled = false;
                        match mouse_event.kind {
                            MouseEventKind::Down(MouseButton::Left) => {
                                debug!("Mouse click at ({}, {})", mouse_event.column, mouse_event.row);
                                debug!("Hit registry has {} zones", hit_registry.len());
                                if let Some(hit) = hit_registry.hit_test(mouse_event.column, mouse_event.row) {
                                    if !mouse_enabled {
                                        continue;
                                    }
                                    debug!("Hit test found action: {:?} in bounds {:?}", hit.action, hit.rect);
                                    if let Err(error) = view_model.update(ViewModelMsg::MouseClick {
                                        action: hit.action,
                                        column: mouse_event.column,
                                        row: mouse_event.row,
                                        bounds: hit.rect,
                                    }) {
                                        error!("Error handling mouse click: {}", error);
                                    }
                                    handled = true;
                                } else {
                                    debug!("No hit found at ({}, {})", mouse_event.column, mouse_event.row);
                                    if mouse_enabled {
                                        // Log all registered zones for debugging
                                        hit_registry.debug_dump();
                                    }
                                }
                            }
                            MouseEventKind::Drag(MouseButton::Left) => {
                                if !mouse_enabled || handoff_suspended {
                                    continue;
                                }
                                debug!("Mouse drag at ({}, {})", mouse_event.column, mouse_event.row);
                                // For drag events, we send MouseDrag messages regardless of hit test
                                // since dragging can continue outside the original hit area
                                if let Err(error) = view_model.update(ViewModelMsg::MouseDrag {
                                    column: mouse_event.column,
                                    row: mouse_event.row,
                                    bounds: view_model.last_textarea_area.unwrap_or_default(),
                                }) {
                                    error!("Error handling mouse drag: {}", error);
                                }
                                handled = true;
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                if !mouse_enabled || handoff_suspended {
                                    continue;
                                }
                                debug!("Mouse up at ({}, {})", mouse_event.column, mouse_event.row);
                                if let Err(error) = view_model.update(ViewModelMsg::MouseUp {
                                    column: mouse_event.column,
                                    row: mouse_event.row,
                                }) {
                                    error!("Error handling mouse up: {}", error);
                                }
                                handled = true;
                            }
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft => {
                                // ScrollLeft included: Ghostty+tmux 3.6 encodes vertical
                                // wheel as SGR buttons 6/7 instead of 4/5.
                                if !mouse_enabled || handoff_suspended {
                                    continue;
                                }
                                if let Err(error) = view_model.update(ViewModelMsg::MouseScrollUp {
                                    column: mouse_event.column,
                                    row: mouse_event.row,
                                }) {
                                    error!("Error handling mouse scroll up: {}", error);
                                }
                                handled = true;
                            }
                            MouseEventKind::ScrollDown | MouseEventKind::ScrollRight => {
                                if !mouse_enabled || handoff_suspended {
                                    continue;
                                }
                                if let Err(error) = view_model.update(ViewModelMsg::MouseScrollDown {
                                    column: mouse_event.column,
                                    row: mouse_event.row,
                                }) {
                                    error!("Error handling mouse scroll down: {}", error);
                                }
                                handled = true;
                            }
                            _ => {}
                        }

                        if handled {
                            if let Err(error) = sync_mouse_capture_setting(
                                &mut applied_mouse_capture,
                                view_model.settings.mouse_enabled(),
                            ) {
                                error!("Failed to sync mouse capture setting: {}", error);
                            }
                            if view_model.take_exit_request() {
                                break;
                            }

                            refresh_ui(
                                &mut view_model,
                                &mut terminal,
                                &mut view_cache,
                                &mut hit_registry,
                                &theme,
                                &automation_snapshot,
                            )?;
                        }
                    }
                    Event::Paste(text) => {
                        debug!(len = text.len(), "Bracketed paste received");
                        if let Err(error) = view_model.update(ViewModelMsg::Paste(text)) {
                            error!("Error handling paste event: {}", error);
                        }
                        if view_model.take_exit_request() {
                            break;
                        }
                        refresh_ui(
                            &mut view_model,
                            &mut terminal,
                            &mut view_cache,
                            &mut hit_registry,
                            &theme,
                            &automation_snapshot,
                        )?;
                    }
                    Event::Resize(_width, _height) => {
                        let _ = terminal.autoresize();
                        // Force full terminal clear on resize: layout changes can leave
                        // stale cells in regions no longer covered by any widget.
                        view_model.needs_full_clear = true;
                        view_model.needs_redraw = true;
                        refresh_ui(
                            &mut view_model,
                            &mut terminal,
                            &mut view_cache,
                            &mut hit_registry,
                            &theme,
                            &automation_snapshot,
                        )?;
                    }
                    _ => {}
                }
            }
            recv(rx_tick) -> _ => {
                let latest_tmux_pane_client_count = ViewModel::current_tmux_pane_client_count();

                if startup_mouse_capture_reapply_ticks_remaining > 0 {
                    if !view_model.is_dashboard_mouse_handoff_suspended()
                        && view_model.settings.mouse_enabled()
                        && latest_tmux_pane_client_count > 0
                    {
                        if let Err(err) = reapply_mouse_capture_setting(
                            &mut applied_mouse_capture,
                            view_model.settings.mouse_enabled(),
                        ) {
                            error!("Failed to reapply startup mouse capture: {err}");
                        }
                        view_model.needs_redraw = true;
                        refresh_ui(
                            &mut view_model,
                            &mut terminal,
                            &mut view_cache,
                            &mut hit_registry,
                            &theme,
                            &automation_snapshot,
                        )?;
                    }
                    startup_mouse_capture_reapply_ticks_remaining =
                        startup_mouse_capture_reapply_ticks_remaining.saturating_sub(1);
                }

                if let Some(trigger_path) = std::env::var_os("AH_TUI_TEST_SUSPEND_DASHBOARD_HANDOFF_TRIGGER")
                    .map(std::path::PathBuf::from)
                {
                    if trigger_path.exists() {
                        let _ = std::fs::remove_file(&trigger_path);
                        view_model.set_dashboard_mouse_handoff_suspended(true);
                        view_model.status_bar.status_message = Some(
                            "Focused task pane • draft mouse actions suspended (F2 to re-enable)"
                                .to_string(),
                        );
                        view_model.needs_redraw = true;
                        if let Err(error) = sync_mouse_capture_setting(
                            &mut applied_mouse_capture,
                            view_model.settings.mouse_enabled(),
                        ) {
                            error!("Failed to apply test handoff suspension: {}", error);
                        }
                    }
                }

                // If the dashboard started detached, the first tmux client that later
                // attaches to this pane needs a fresh mouse-capture enable on its own
                // terminal. Reapply exactly on the 0 -> >0 client transition so later
                // attaches inherit clickable dashboard controls without the per-tick
                // redraw churn that made the tmux integration harness flaky.
                if !view_model.is_dashboard_mouse_handoff_suspended()
                    && view_model.settings.mouse_enabled()
                    && current_tmux_pane_client_count == 0
                    && latest_tmux_pane_client_count > 0
                {
                    if let Err(err) = reapply_mouse_capture_setting(
                        &mut applied_mouse_capture,
                        view_model.settings.mouse_enabled(),
                    ) {
                        error!("Failed to reapply mouse capture after tmux client attach: {err}");
                    }
                    view_model.needs_redraw = true;
                    refresh_ui(
                        &mut view_model,
                        &mut terminal,
                        &mut view_cache,
                        &mut hit_registry,
                        &theme,
                        &automation_snapshot,
                    )?;
                    current_tmux_pane_client_count = latest_tmux_pane_client_count;
                    continue;
                }

                // If we handed off mouse to tmux for an agent pane, proactively re-enable
                // mouse capture once a tmux client has actually returned to the dashboard
                // pane. Re-enabling earlier while the client is still focused on the task
                // window drops the first real post-F1 click.
                if view_model.is_dashboard_mouse_handoff_suspended()
                    && latest_tmux_pane_client_count > 0
                    && view_model.clear_dashboard_mouse_handoff_suspension()
                {
                    if let Err(err) = reapply_mouse_capture_setting(
                        &mut applied_mouse_capture,
                        view_model.settings.mouse_enabled(),
                    ) {
                        error!("Failed to re-enable mouse capture after focus return (tick): {err}");
                    }
                    // Force immediate redraw so hit-testing reflects restored mouse capture.
                    view_model.needs_redraw = true;
                    refresh_ui(
                        &mut view_model,
                        &mut terminal,
                        &mut view_cache,
                        &mut hit_registry,
                        &theme,
                        &automation_snapshot,
                    )?;
                    current_tmux_pane_client_count = latest_tmux_pane_client_count;
                    continue;
                }

                if let Err(error) = view_model.update(ViewModelMsg::Tick) {
                    error!("Error handling tick event: {}", error);
                }
                if let Err(error) = sync_mouse_capture_setting(
                    &mut applied_mouse_capture,
                    view_model.settings.mouse_enabled(),
                ) {
                    error!("Failed to sync mouse capture setting: {}", error);
                }
                current_tmux_pane_client_count = latest_tmux_pane_client_count;

                if view_model.take_exit_request() {
                    break;
                }

                refresh_ui(
                    &mut view_model,
                    &mut terminal,
                    &mut view_cache,
                    &mut hit_registry,
                    &theme,
                    &automation_snapshot,
                )?;
            }
        }
    }

    // Kill any tmux windows/sessions created by this process. This covers all exit paths:
    // ESC-twice (take_exit_request already does this but it's idempotent), Ctrl-C (running
    // flag), and channel close.
    ViewModel::best_effort_kill_all_ah_tmux_windows();
    ViewModel::best_effort_kill_all_ah_tmux_sessions();

    // Restore terminal state (LeaveAlternateScreen, DisableRawMode, etc.) BEFORE killing
    // our own tmux session. Killing the session closes stdout/stderr, so any escape
    // sequences written afterwards can't reach the terminal — they get buffered and
    // dumped as gibberish when the parent shell regains control.
    terminal::cleanup_terminal();

    // If we're running inside a tmux session, kill our own session as a final cleanup step.
    // This prevents orphaned tmux server processes when the dashboard was launched via
    // `create_and_enter_multiplexer_session` (the common path from `ah tui`).
    if std::env::var_os("TMUX").is_some() {
        // Query current session name and kill it. This is safe because we're already exiting.
        // Uses tmux_command() to target the correct server (isolated dev or default).
        if let Ok(output) = ViewModel::tmux_command()
            .args(["display-message", "-p", "#{session_name}"])
            .output()
        {
            if output.status.success() {
                let session_name = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !session_name.is_empty() {
                    let _ = ViewModel::tmux_command()
                        .args(["kill-session", "-t", &session_name])
                        .status();
                }
            }
        }
    }

    Ok(())
}

fn refresh_ui(
    view_model: &mut ViewModel,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    view_cache: &mut ViewCache,
    hit_registry: &mut HitTestRegistry<MouseAction>,
    theme: &Theme,
    automation_snapshot: &Arc<Mutex<AutomationSnapshot>>,
) -> Result<(), Box<dyn std::error::Error>> {
    view_model.process_pending_task_events();
    view_model.update_footer();

    // Macro to draw a frame and sync cursor style, avoiding closure lifetime
    // issues caused by `terminal.draw(|frame| ...)` capturing references.
    macro_rules! draw_and_sync_cursor {
        ($terminal:expr, $vm:expr, $vc:expr, $hr:expr, $theme:expr) => {{
            let draw_result = $terminal.draw(|frame| {
                let size = frame.area();
                view::render(frame, $vm, $vc, $hr, $theme);
                modals::render_modals(frame, $vm, size, $theme, $hr);
            });
            // Sync cursor style *after* terminal.draw() to avoid writing raw
            // escape sequences to stdout while ratatui builds its back buffer.
            // Doing so inside the draw closure would bypass the double-buffer
            // diff mechanism and inject cursor-style escapes mid-frame.
            // We keep this inside the synchronized update window so the cursor
            // style change is atomic with the frame update.
            $vc.sync_cursor_style($vm.cursor_style).unwrap_or_else(|e| {
                warn!("Failed to sync cursor style: {}", e);
            });
            draw_result
        }};
    }

    if view_model.needs_full_clear {
        // Invalidate ratatui's diff state by swapping buffers, which resets the
        // comparison buffer to all-default cells. The next draw() will diff the
        // freshly-rendered frame against these defaults, forcing every non-default
        // cell to be rewritten — effectively a full redraw.
        //
        // Unlike terminal.clear() which sends CSI 2J (visible screen flash),
        // swap_buffers() only touches ratatui's internal double buffers without
        // writing anything to the terminal. This eliminates the flicker that
        // terminal.clear() caused, especially in tmux.
        terminal.swap_buffers();
        crossterm::execute!(std::io::stdout(), BeginSynchronizedUpdate)?;
        let draw_result =
            draw_and_sync_cursor!(terminal, view_model, view_cache, hit_registry, theme);
        crossterm::execute!(std::io::stdout(), EndSynchronizedUpdate)?;
        draw_result?;
        view_model.needs_full_clear = false;
        view_model.needs_redraw = false;
    } else if view_model.needs_redraw {
        // Wrap the frame update in DEC Synchronized Output so that tmux treats
        // the entire draw as an atomic operation, preventing partial-frame
        // rendering (screen tearing / visual artifacts).
        crossterm::execute!(std::io::stdout(), BeginSynchronizedUpdate)?;
        let draw_result =
            draw_and_sync_cursor!(terminal, view_model, view_cache, hit_registry, theme);
        crossterm::execute!(std::io::stdout(), EndSynchronizedUpdate)?;
        draw_result?;
        view_model.needs_redraw = false;
    }

    update_automation_snapshot(automation_snapshot, view_model, hit_registry);

    Ok(())
}

fn build_dashboard_control_bridge(
    snapshot: Arc<Mutex<AutomationSnapshot>>,
    tx_ui: chan::Sender<ViewModelMsg>,
) -> ah_core::control_socket::DashboardControlBridge {
    let inspect_snapshot = snapshot.clone();
    let click_snapshot = snapshot;
    let click_tx_ui = tx_ui;
    let key_input_tx_ui = click_tx_ui.clone();
    let draft_set_tx_ui = click_tx_ui.clone();
    let draft_set_agents_tx_ui = click_tx_ui.clone();
    let draft_reset_tx_ui = click_tx_ui.clone();

    ah_core::control_socket::DashboardControlBridge {
        inspect: Arc::new(move |params| {
            let scope = params.get("scope").and_then(|value| value.as_str());
            let snapshot = inspect_snapshot
                .lock()
                .map_err(|_| "Automation snapshot lock poisoned".to_string())?
                .clone();
            Ok(snapshot_for_scope(&snapshot, scope))
        }),
        click: Arc::new(move |params| {
            let target_id = params.get("target_id").and_then(|value| value.as_str());
            let column = params
                .get("col")
                .or_else(|| params.get("column"))
                .and_then(|value| value.as_u64())
                .and_then(|value| u16::try_from(value).ok());
            let row = params
                .get("row")
                .and_then(|value| value.as_u64())
                .and_then(|value| u16::try_from(value).ok());
            let count = params
                .get("count")
                .and_then(|value| value.as_u64())
                .and_then(|value| u8::try_from(value).ok())
                .unwrap_or(1);
            let button = params.get("button").and_then(|value| value.as_str()).unwrap_or("left");

            if button != "left" {
                return Err(format!(
                    "Unsupported dashboard button '{}': only left-click is currently supported",
                    button
                ));
            }
            if count == 0 || count > 2 {
                return Err(format!(
                    "Unsupported click count {}: only single and double click are supported",
                    count
                ));
            }

            let snapshot = click_snapshot
                .lock()
                .map_err(|_| "Automation snapshot lock poisoned".to_string())?
                .clone();

            let target = if let Some(target_id) = target_id {
                snapshot
                    .targets
                    .iter()
                    .find(|target| target.id == target_id)
                    .cloned()
                    .ok_or_else(|| format!("Unknown dashboard target_id '{}'", target_id))?
            } else if let (Some(column), Some(row)) = (column, row) {
                snapshot
                    .targets
                    .iter()
                    .rev()
                    .find(|target| rect_contains(target.rect, column, row))
                    .cloned()
                    .ok_or_else(|| {
                        format!(
                            "No clickable dashboard target registered at coordinates ({}, {})",
                            column, row
                        )
                    })?
            } else {
                return Err(
                    "Dashboard click requires either target_id or both col and row".to_string(),
                );
            };

            let click_column = column.unwrap_or_else(|| target.rect.x + target.rect.width / 2);
            let click_row = row.unwrap_or_else(|| target.rect.y + target.rect.height / 2);
            let (reply_tx, reply_rx) = chan::bounded(1);

            for _ in 0..count {
                click_tx_ui
                    .send(ViewModelMsg::ControlMouseClick {
                        action: target.action.clone(),
                        column: click_column,
                        row: click_row,
                        bounds: target.rect,
                        reply: reply_tx.clone(),
                    })
                    .map_err(|error| format!("Failed to dispatch dashboard click: {}", error))?;

                reply_rx
                    .recv_timeout(CONTROL_ACTION_TIMEOUT)
                    .map_err(|error| {
                        format!("Timed out waiting for dashboard click to apply: {}", error)
                    })?
                    .map_err(|error| format!("Dashboard click failed: {}", error))?;
            }

            Ok(serde_json::json!({
                "clicked": true,
                "route": "control_socket",
                "target": "dashboard",
                "target_id": target.id,
                "resolved": {
                    "col": click_column,
                    "row": click_row,
                    "count": count,
                    "button": button,
                }
            }))
        }),
        key_input: Arc::new(move |params| {
            let literal = params.get("literal").and_then(|value| value.as_str());
            let keys = params
                .get("keys")
                .and_then(|value| value.as_array())
                .cloned()
                .unwrap_or_default();

            let mut normalized_keys = Vec::new();
            if let Some(literal) = literal {
                normalized_keys.extend(parse_literal_key_events(literal)?);
            }
            for key in keys {
                let key = key.as_str().ok_or_else(|| {
                    "Dashboard key input expects string entries in 'keys'".to_string()
                })?;
                normalized_keys.push(parse_automation_key_event(key)?);
            }

            if normalized_keys.is_empty() {
                return Err("Dashboard key input requires either 'literal' or 'keys'".to_string());
            }

            let (reply_tx, reply_rx) = chan::bounded(1);
            let sent_count = normalized_keys.len();

            key_input_tx_ui
                .send(ViewModelMsg::ControlKeyInput {
                    keys: normalized_keys,
                    reply: reply_tx,
                })
                .map_err(|error| format!("Failed to dispatch dashboard key input: {}", error))?;

            reply_rx
                .recv_timeout(CONTROL_ACTION_TIMEOUT)
                .map_err(|error| {
                    format!(
                        "Timed out waiting for dashboard key input to apply: {}",
                        error
                    )
                })?
                .map_err(|error| format!("Dashboard key input failed: {}", error))?;

            Ok(serde_json::json!({
                "sent": true,
                "route": "control_socket",
                "target": "dashboard",
                "key_count": sent_count,
                "literal_length": literal.map(|value| value.chars().count()).unwrap_or(0),
            }))
        }),
        draft_set_text: Arc::new(move |params| {
            let draft_index = params
                .get("draft_index")
                .and_then(|value| value.as_u64())
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(0);
            let text = params.get("text").and_then(|value| value.as_str()).ok_or_else(|| {
                "Dashboard draft update requires a string 'text' param".to_string()
            })?;
            let (reply_tx, reply_rx) = chan::bounded(1);

            draft_set_tx_ui
                .send(ViewModelMsg::ControlSetDraftText {
                    draft_index,
                    text: text.to_string(),
                    reply: reply_tx,
                })
                .map_err(|error| format!("Failed to dispatch dashboard draft update: {}", error))?;

            reply_rx
                .recv_timeout(CONTROL_ACTION_TIMEOUT)
                .map_err(|error| {
                    format!("Timed out waiting for dashboard draft update: {}", error)
                })?
                .map_err(|error| format!("Dashboard draft update failed: {}", error))?;

            Ok(serde_json::json!({
                "updated": true,
                "route": "control_socket",
                "target": "dashboard_draft",
                "draft_index": draft_index,
                "text_length": text.chars().count(),
            }))
        }),
        draft_set_agents: Arc::new(move |params| {
            let draft_index = params
                .get("draft_index")
                .and_then(|value| value.as_u64())
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(0);
            let model_names: Vec<String> = params
                .get("model_names")
                .and_then(|value| value.as_array())
                .ok_or_else(|| {
                    "Dashboard draft agent replacement requires a string array 'model_names' param"
                        .to_string()
                })?
                .iter()
                .map(|value| {
                    value.as_str().map(|s| s.to_string()).ok_or_else(|| {
                        "Dashboard draft agent replacement requires string 'model_names' entries"
                            .to_string()
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let (reply_tx, reply_rx) = chan::bounded(1);

            draft_set_agents_tx_ui
                .send(ViewModelMsg::ControlSetDraftAgents {
                    draft_index,
                    model_names: model_names.clone(),
                    reply: reply_tx,
                })
                .map_err(|error| {
                    format!(
                        "Failed to dispatch dashboard draft agent replacement: {}",
                        error
                    )
                })?;

            reply_rx
                .recv_timeout(CONTROL_ACTION_TIMEOUT)
                .map_err(|error| {
                    format!(
                        "Timed out waiting for dashboard draft agent replacement: {}",
                        error
                    )
                })?
                .map_err(|error| format!("Dashboard draft agent replacement failed: {}", error))?;

            Ok(serde_json::json!({
                "updated": true,
                "route": "control_socket",
                "target": "dashboard_draft_agents",
                "draft_index": draft_index,
                "model_names": model_names,
            }))
        }),
        draft_reset: Arc::new(move |params| {
            let keep = params
                .get("keep")
                .and_then(|value| value.as_u64())
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(1);
            let clear_text =
                params.get("clear_text").and_then(|value| value.as_bool()).unwrap_or(false);
            let (reply_tx, reply_rx) = chan::bounded(1);

            draft_reset_tx_ui
                .send(ViewModelMsg::ControlResetDrafts {
                    keep,
                    clear_text,
                    reply: reply_tx,
                })
                .map_err(|error| format!("Failed to dispatch dashboard draft reset: {}", error))?;

            reply_rx
                .recv_timeout(CONTROL_ACTION_TIMEOUT)
                .map_err(|error| format!("Timed out waiting for dashboard draft reset: {}", error))?
                .map_err(|error| format!("Dashboard draft reset failed: {}", error))?;

            Ok(serde_json::json!({
                "reset": true,
                "route": "control_socket",
                "target": "dashboard_drafts",
                "keep": keep.max(1),
                "clear_text": clear_text,
            }))
        }),
    }
}

fn parse_literal_key_events(literal: &str) -> Result<Vec<KeyEvent>, String> {
    literal.chars().map(parse_literal_char_event).collect()
}

fn parse_literal_char_event(ch: char) -> Result<KeyEvent, String> {
    match ch {
        '\n' => Ok(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        '\t' => Ok(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty())),
        c if c.is_control() => Err(format!(
            "Unsupported control character U+{:04X} in dashboard literal input",
            c as u32
        )),
        c => Ok(KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty())),
    }
}

fn parse_automation_key_event(raw: &str) -> Result<KeyEvent, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Dashboard key input cannot contain an empty key".to_string());
    }

    let normalized = trimmed.replace('+', "-");
    let parts = normalized.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    if parts.is_empty() {
        return Err(format!("Unsupported dashboard key syntax '{}'", raw));
    }

    let mut modifiers = KeyModifiers::empty();
    let base = *parts
        .last()
        .ok_or_else(|| format!("Unsupported dashboard key syntax '{}'", raw))?;

    for modifier in &parts[..parts.len().saturating_sub(1)] {
        match modifier.to_ascii_lowercase().as_str() {
            "c" | "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
            "s" | "shift" => modifiers |= KeyModifiers::SHIFT,
            "a" | "alt" | "meta" => modifiers |= KeyModifiers::ALT,
            _ => {
                return Err(format!(
                    "Unsupported dashboard key modifier '{}' in '{}'",
                    modifier, raw
                ));
            }
        }
    }

    let base_lower = base.to_ascii_lowercase();
    if modifiers.contains(KeyModifiers::CONTROL) && base_lower == "j" {
        return Ok(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    }

    let code = match base_lower.as_str() {
        "backspace" | "bs" => KeyCode::Backspace,
        "enter" | "return" | "ret" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "esc" | "escape" => KeyCode::Esc,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "delete" | "del" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        _ if base_lower.starts_with('f') => {
            let num = base_lower[1..]
                .parse::<u8>()
                .map_err(|_| format!("Unsupported function key '{}'", raw))?;
            KeyCode::F(num)
        }
        _ => {
            let mut chars = base.chars();
            let ch = chars.next().ok_or_else(|| format!("Unsupported dashboard key '{}'", raw))?;
            if chars.next().is_some() {
                return Err(format!("Unsupported dashboard key '{}'", raw));
            }
            KeyCode::Char(ch)
        }
    };

    Ok(KeyEvent::new(code, modifiers))
}

fn automation_slug(text: &str) -> String {
    let mut slug = String::new();
    let mut previous_was_separator = false;

    for ch in text.trim().chars() {
        let lowered = ch.to_ascii_lowercase();
        if lowered.is_ascii_alphanumeric() {
            slug.push(lowered);
            previous_was_separator = false;
        } else if !previous_was_separator {
            slug.push('-');
            previous_was_separator = true;
        }
    }

    slug.trim_matches('-').to_string()
}

fn modal_option_target_id(view_model: &ViewModel, kind: &str, index: usize) -> String {
    let descriptor = modal_option_descriptor(view_model, kind, index)
        .map(|value| automation_slug(&value))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| index.to_string());

    format!("modal-option:{kind}:{index}:{descriptor}")
}

fn modal_group_target_id(view_model: &ViewModel, kind: &str, index: usize) -> String {
    let descriptor = modal_group_descriptor(view_model, kind, index)
        .map(|value| automation_slug(&value))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| index.to_string());

    format!("modal-group:{kind}:{index}:{descriptor}")
}

fn modal_group_descriptor(view_model: &ViewModel, kind: &str, index: usize) -> Option<String> {
    match kind {
        "agent_selector" => view_model.active_modal.as_ref().and_then(|modal| {
            modal.filtered_options.get(index).and_then(|option| match option {
                crate::view_model::agents_selector_model::FilteredOption::Separator { label } => {
                    label
                        .as_ref()
                        .map(|value| value.trim_start_matches('▾').trim_start_matches('▸').trim())
                        .filter(|value| !value.is_empty())
                        .map(ToString::to_string)
                }
                _ => None,
            })
        }),
        _ => None,
    }
}

fn launch_options_field_target_id(index: usize) -> String {
    let descriptor = match index {
        1 => "sandbox-profile",
        2 => "working-copy-mode",
        3 => "fs-snapshots",
        4 => "devcontainer-path-tag",
        5 => "allow-egress",
        6 => "allow-containers",
        7 => "allow-vms",
        8 => "allow-web-search",
        10 => "interactive-mode",
        11 => "output-format",
        12 => "agent-ui-style",
        13 => "task-executor",
        14 => "nodejs-interpreter",
        15 => "record-session",
        16 => "arena-mode",
        17 => "timeout",
        18 => "llm-provider",
        19 => "environment-variables",
        21 => "delivery-method",
        22 => "target-branch",
        23 => "create-task-files",
        24 => "create-metadata-commits",
        25 => "notifications",
        26 => "labels",
        27 => "fleet",
        _ => "",
    };

    if descriptor.is_empty() {
        format!("modal-field:launch_options:{index}")
    } else {
        format!("modal-field:launch_options:{index}:{descriptor}")
    }
}

fn settings_tab_target_id(index: usize) -> Option<String> {
    let tabs = crate::view_model::settings_dialog::SettingsTab::all();
    let tab = tabs.get(index)?;
    Some(format!(
        "modal-tab:settings:{index}:{}",
        automation_slug(tab.display_name())
    ))
}

fn settings_field_target_id(view_model: &ViewModel, index: usize) -> Option<String> {
    let settings_dialog = view_model.settings_dialog.as_ref()?;
    Some(format!(
        "modal-field:settings:{}:{index}",
        automation_slug(settings_dialog.active_tab.display_name())
    ))
}

fn modal_option_descriptor(view_model: &ViewModel, kind: &str, index: usize) -> Option<String> {
    match kind {
        "repository_selector" => view_model
            .repository_selector
            .as_ref()
            .and_then(|selector| selector.filtered_repositories.get(index))
            .map(|item| item.full_path.clone()),
        "branch_selector" => view_model
            .branch_selector
            .as_ref()
            .and_then(|selector| selector.filtered_branches.get(index))
            .map(|item| item.name.clone()),
        "agent_selector" => view_model.active_modal.as_ref().and_then(|modal| {
            modal.filtered_options.get(index).and_then(|option| match option {
                crate::view_model::agents_selector_model::FilteredOption::Option {
                    text, ..
                } => Some(text.trim().to_string()),
                _ => None,
            })
        }),
        _ => view_model.active_modal.as_ref().and_then(|modal| {
            modal.filtered_options.get(index).and_then(|option| match option {
                crate::view_model::agents_selector_model::FilteredOption::Option {
                    text, ..
                } => Some(text.clone()),
                _ => None,
            })
        }),
    }
}

fn snapshot_for_scope(snapshot: &AutomationSnapshot, scope: Option<&str>) -> serde_json::Value {
    match scope.unwrap_or("summary") {
        "targets" => serde_json::json!({
            "attached": snapshot.inspect.get("attached").cloned().unwrap_or(serde_json::Value::Bool(true)),
            "instance": snapshot.inspect.get("instance").cloned().unwrap_or(serde_json::Value::String("default".to_string())),
            "route": snapshot.inspect.get("route").cloned().unwrap_or(serde_json::Value::String("control_socket".to_string())),
            "control_socket": snapshot.inspect.get("control_socket").cloned().unwrap_or(serde_json::Value::Null),
            "tmux": snapshot.inspect.get("tmux").cloned().unwrap_or(serde_json::Value::Null),
            "dashboard": {
                "focus": snapshot.inspect.pointer("/dashboard/focus").cloned().unwrap_or(serde_json::Value::Null),
                "active_modal": snapshot.inspect.pointer("/dashboard/active_modal").cloned().unwrap_or(serde_json::Value::Null),
                "targets": snapshot.inspect.pointer("/dashboard/targets").cloned().unwrap_or(serde_json::json!([])),
            }
        }),
        "all" | "capture" => snapshot.inspect.clone(),
        _ => serde_json::json!({
            "attached": snapshot.inspect.get("attached").cloned().unwrap_or(serde_json::Value::Bool(true)),
            "instance": snapshot.inspect.get("instance").cloned().unwrap_or(serde_json::Value::String("default".to_string())),
            "route": snapshot.inspect.get("route").cloned().unwrap_or(serde_json::Value::String("control_socket".to_string())),
            "control_socket": snapshot.inspect.get("control_socket").cloned().unwrap_or(serde_json::Value::Null),
            "tmux": snapshot.inspect.get("tmux").cloned().unwrap_or(serde_json::Value::Null),
            "dashboard": {
                "focus": snapshot.inspect.pointer("/dashboard/focus").cloned().unwrap_or(serde_json::Value::Null),
                "active_modal": snapshot.inspect.pointer("/dashboard/active_modal").cloned().unwrap_or(serde_json::Value::Null),
                "visible_tasks": snapshot.inspect.pointer("/dashboard/visible_tasks").cloned().unwrap_or(serde_json::json!([])),
                "visible_sessions": snapshot.inspect.pointer("/dashboard/visible_sessions").cloned().unwrap_or(serde_json::json!([])),
            }
        }),
    }
}

fn update_automation_snapshot(
    automation_snapshot: &Arc<Mutex<AutomationSnapshot>>,
    view_model: &ViewModel,
    hit_registry: &HitTestRegistry<MouseAction>,
) {
    let inspect = build_automation_inspect_payload(view_model, hit_registry);
    let targets = build_automation_targets(view_model, hit_registry);

    if let Ok(mut snapshot) = automation_snapshot.lock() {
        snapshot.inspect = inspect;
        snapshot.targets = targets;
    }
}

fn build_automation_inspect_payload(
    view_model: &ViewModel,
    hit_registry: &HitTestRegistry<MouseAction>,
) -> serde_json::Value {
    let instance = std::env::var("AH_INSTANCE_NAME").unwrap_or_else(|_| "default".to_string());
    let tmux = current_tmux_metadata();
    let automation_targets = build_automation_targets(view_model, hit_registry);
    let visible_task_card_ids = automation_visible_task_card_ids(&automation_targets);
    let task_actions = automation_task_actions_by_id(&automation_targets);

    let visible_tasks = view_model
        .filtered_task_indices()
        .iter()
        .filter_map(|task_index| {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            if !visible_task_card_ids.contains(&card.id) {
                return None;
            }
            let session_ids =
                view_model.task_session_ids.get(&card.id).cloned().unwrap_or_default();
            let launch_contract = view_model.task_launch_contracts.get(&card.id);
            let actions = task_actions
                .get(&card.id)
                .map(|actions| actions.iter().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            Some(serde_json::json!({
                "task_id": card.id,
                "title": card.title,
                "status": task_state_name(card.metadata.state),
                "repository": card.metadata.repository,
                "branch": card.metadata.branch,
                "session_ids": session_ids,
                "session_count": session_ids.len(),
                "task_info_sandbox_profile": card.info.sandbox_profile,
                "task_info_sandbox_detail": card.info.sandbox_detail,
                "launch_contract_sandbox_profile": launch_contract.and_then(|info| info.sandbox_profile.clone()),
                "launch_contract_sandbox_detail": launch_contract.and_then(|info| info.sandbox_detail.clone()),
                "launch_command": card.launch_command,
                "target_id": format!("task-card:{}", card.id),
                "actions": actions,
            }))
        })
        .collect::<Vec<_>>();

    let drafts = view_model
        .draft_cards
        .iter()
        .enumerate()
        .map(|(draft_index, card)| {
            serde_json::json!({
                "draft_id": card.id,
                "draft_index": draft_index,
                "description": card.description.lines().join("\n"),
                "repository": card.repository.clone(),
                "branch": card.branch.clone(),
                "selected_agents": card.selected_agents.iter().map(|agent| agent.display_name.clone()).collect::<Vec<_>>(),
                "arena_mode_enabled": card.arena_mode_enabled,
                "arena_opponent": card.arena_opponent.as_ref().map(|agent| agent.display_name.clone()),
                "sandbox_profile": card.advanced_options.as_ref().map(|options| options.sandbox_profile.clone()),
                "working_copy_mode": card.advanced_options.as_ref().map(|options| options.working_copy_mode.clone()),
                "fs_snapshots": card.advanced_options.as_ref().map(|options| options.fs_snapshots.clone()),
                "arena_non_interactive": card.advanced_options.as_ref().map(|options| options.arena_non_interactive),
            })
        })
        .collect::<Vec<_>>();

    let targets = automation_targets
        .into_iter()
        .map(|target| {
            serde_json::json!({
                "id": target.id,
                "col": target.rect.x + target.rect.width / 2,
                "row": target.rect.y + target.rect.height / 2,
                "x": target.rect.x,
                "y": target.rect.y,
                "width": target.rect.width,
                "height": target.rect.height,
            })
        })
        .collect::<Vec<_>>();

    serde_json::json!({
        "attached": true,
        "instance": instance,
        "route": "control_socket",
        "control_socket": ah_core::control_socket::control_socket_path().display().to_string(),
        "tmux": tmux,
        "dashboard": {
            "focus": describe_dashboard_focus(view_model),
            "active_modal": describe_active_modal(view_model),
            "drafts": drafts,
            "status_bar": {
                "status_message": view_model.status_bar.status_message.clone(),
                "error_message": view_model.status_bar.error_message.clone(),
            },
            "visible_tasks": visible_tasks,
            "visible_sessions": [],
            "targets": targets,
        }
    })
}

fn automation_task_actions_by_id(
    targets: &[AutomationTarget],
) -> HashMap<String, BTreeSet<String>> {
    let mut grouped = HashMap::<String, BTreeSet<String>>::new();

    for target in targets {
        let Some(stripped) = target.id.strip_prefix("task-action:") else {
            continue;
        };
        let mut parts = stripped.splitn(2, ':');
        let Some(task_id) = parts.next().filter(|task_id| !task_id.is_empty()) else {
            continue;
        };
        let Some(action) = parts.next().filter(|action| !action.is_empty()) else {
            continue;
        };
        grouped.entry(task_id.to_string()).or_default().insert(action.to_string());
    }

    grouped
}

fn automation_visible_task_card_ids(targets: &[AutomationTarget]) -> HashSet<String> {
    targets
        .iter()
        .filter_map(|target| {
            target
                .id
                .strip_prefix("task-card:")
                .filter(|task_id| !task_id.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn build_automation_targets(
    view_model: &ViewModel,
    hit_registry: &HitTestRegistry<MouseAction>,
) -> Vec<AutomationTarget> {
    let mut targets = Vec::new();
    let mut seen = HashSet::new();

    for zone in hit_registry.zones() {
        let Some(id) = target_id_for_action(view_model, &zone.action) else {
            continue;
        };
        if seen.insert(id.clone()) {
            targets.push(AutomationTarget {
                id,
                rect: zone.rect,
                action: zone.action.clone(),
            });
        }
    }

    targets
}

fn target_id_for_action(view_model: &ViewModel, action: &MouseAction) -> Option<String> {
    match action {
        MouseAction::FocusDraftTextarea(_) => Some("draft-action:new-task".to_string()),
        MouseAction::ToggleArenaMode => Some("draft-action:arena".to_string()),
        MouseAction::ActivateRepositoryModal => Some("draft-action:repository".to_string()),
        MouseAction::ActivateBranchModal => Some("draft-action:branch".to_string()),
        MouseAction::ActivateModelModal => Some("draft-action:agent".to_string()),
        MouseAction::ActivateOpponentModelModal => Some("draft-action:opponent-agent".to_string()),
        MouseAction::ActivateAdvancedOptionsModal => Some("draft-action:advanced".to_string()),
        MouseAction::LaunchTask | MouseAction::ActivateGoButton => {
            Some("draft-action:go".to_string())
        }
        MouseAction::SelectCard(index) if *index > 0 => {
            let task_index = index.saturating_sub(1);
            let card = view_model.task_cards.get(task_index)?.lock().ok()?;
            Some(format!("task-card:{}", card.id))
        }
        MouseAction::OpenTaskWindow(task_index) => {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            Some(format!("task-action:{}:open", card.id))
        }
        MouseAction::OpenTaskInfo(task_index) => {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            Some(format!("task-action:{}:info", card.id))
        }
        MouseAction::StopTask(task_index) => {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            Some(format!("task-action:{}:stop", card.id))
        }
        MouseAction::DeleteTask(task_index) => {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            Some(format!("task-action:{}:clear", card.id))
        }
        MouseAction::ArenaKeepLeft(task_index) => {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            Some(format!("task-action:{}:keep-left", card.id))
        }
        MouseAction::ArenaKeepRight(task_index) => {
            let card = view_model.task_cards.get(*task_index)?.lock().ok()?;
            Some(format!("task-action:{}:keep-right", card.id))
        }
        MouseAction::ModalSelectOption(index) => {
            let kind = active_modal_kind(view_model)?;
            Some(modal_option_target_id(view_model, kind, *index))
        }
        MouseAction::ToggleAgentGroup(index) => {
            let kind = active_modal_kind(view_model)?;
            Some(modal_group_target_id(view_model, kind, *index))
        }
        MouseAction::ModalApplyChanges => {
            let kind = active_modal_kind(view_model)?;
            Some(format!("modal-button:{}:accept", kind))
        }
        MouseAction::ModalCancelChanges => {
            let kind = active_modal_kind(view_model)?;
            Some(format!("modal-button:{}:cancel", kind))
        }
        MouseAction::LaunchOptionsSelectField(index) => {
            Some(launch_options_field_target_id(*index))
        }
        MouseAction::LaunchOptionsSelectAction(10) => {
            Some("modal-button:launch_options:settings".to_string())
        }
        MouseAction::CreateNewBranch => Some("modal-button:branch_selector:create-new".to_string()),
        MouseAction::SettingsSelectTab(index) => settings_tab_target_id(*index),
        MouseAction::SettingsSelectField(index) => settings_field_target_id(view_model, *index),
        _ => None,
    }
}

fn active_modal_kind(view_model: &ViewModel) -> Option<&'static str> {
    match view_model.modal_state {
        crate::view_model::ModalState::None => None,
        crate::view_model::ModalState::TaskSearch => Some("task_search"),
        crate::view_model::ModalState::ShortcutHelp => Some("shortcut_help"),
        crate::view_model::ModalState::RepositorySearch => Some("repository_selector"),
        crate::view_model::ModalState::BranchSearch => Some("branch_selector"),
        crate::view_model::ModalState::BranchCreation => Some("branch_creation"),
        crate::view_model::ModalState::ModelSearch => Some("agent_selector"),
        crate::view_model::ModalState::Settings => Some("settings"),
        crate::view_model::ModalState::LaunchOptions => Some("launch_options"),
        crate::view_model::ModalState::TaskInfo => Some("task_info"),
    }
}

fn describe_active_modal(view_model: &ViewModel) -> serde_json::Value {
    let Some(kind) = active_modal_kind(view_model) else {
        return serde_json::Value::Null;
    };

    let title = view_model
        .active_modal
        .as_ref()
        .map(|modal| modal.title.clone())
        .unwrap_or_default();
    let input_value = view_model
        .active_modal
        .as_ref()
        .map(|modal| modal.input_value.clone())
        .unwrap_or_default();
    let options = describe_active_modal_options(view_model, kind);
    let selected_index = active_modal_selected_index(view_model, kind);
    let message = match kind {
        "repository_selector" => view_model
            .repository_selector
            .as_ref()
            .and_then(|selector| selector.error_message.clone()),
        "branch_selector" => view_model
            .branch_selector
            .as_ref()
            .and_then(|selector| selector.error_message.clone()),
        _ => view_model.status_bar.error_message.clone(),
    };
    let restriction_hint = if kind == "branch_selector" {
        view_model
            .branch_selector
            .as_ref()
            .and_then(|selector| selector.restriction_hint.clone())
    } else {
        None
    };
    let restricted = if kind == "branch_selector" {
        view_model
            .branch_selector
            .as_ref()
            .map(|selector| selector.is_in_place_restricted)
    } else {
        None
    };

    serde_json::json!({
        "kind": kind,
        "title": title,
        "input_value": input_value,
        "selected_index": selected_index,
        "option_count": options.len(),
        "options": options,
        "message": message,
        "restriction_hint": restriction_hint,
        "restricted": restricted,
    })
}

fn active_modal_selected_index(view_model: &ViewModel, kind: &str) -> usize {
    match kind {
        "launch_options" => view_model
            .active_modal
            .as_ref()
            .and_then(|modal| match &modal.modal_type {
                crate::view_model::ModalType::LaunchOptions { view_model } => {
                    Some(view_model.selected_option_index)
                }
                _ => None,
            })
            .unwrap_or_default(),
        "repository_selector" => view_model
            .repository_selector
            .as_ref()
            .map(|selector| selector.selected_index)
            .unwrap_or_default(),
        "branch_selector" => view_model
            .branch_selector
            .as_ref()
            .map(|selector| selector.selected_index)
            .unwrap_or_default(),
        _ => view_model
            .active_modal
            .as_ref()
            .map(|modal| modal.selected_index)
            .unwrap_or_default(),
    }
}

fn describe_active_modal_options(view_model: &ViewModel, kind: &str) -> Vec<serde_json::Value> {
    match kind {
        "repository_selector" => view_model
            .repository_selector
            .as_ref()
            .map(|selector| {
                selector
                    .filtered_repositories
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        serde_json::json!({
                            "id": modal_option_target_id(view_model, kind, index),
                            "kind": "option",
                            "text": item.full_path,
                            "selected": index == selector.selected_index,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        "branch_selector" => view_model
            .branch_selector
            .as_ref()
            .map(|selector| {
                selector
                    .filtered_branches
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        serde_json::json!({
                            "id": modal_option_target_id(view_model, kind, index),
                            "kind": "option",
                            "text": item.name,
                            "selected": index == selector.selected_index,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => view_model
            .active_modal
            .as_ref()
            .map(|modal| {
                modal
                    .filtered_options
                    .iter()
                    .enumerate()
                    .map(|(index, option)| match option {
                        crate::view_model::agents_selector_model::FilteredOption::Option {
                            text,
                            ..
                        } => serde_json::json!({
                            "id": modal_option_target_id(view_model, kind, index),
                            "kind": "option",
                            "text": text.trim(),
                            "selected": index == modal.selected_index,
                        }),
                        crate::view_model::agents_selector_model::FilteredOption::Separator {
                            label,
                        } => serde_json::json!({
                            "id": modal_group_target_id(view_model, kind, index),
                            "kind": "group",
                            "text": label.as_deref().unwrap_or_default(),
                            "selected": index == modal.selected_index,
                        }),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn describe_dashboard_focus(view_model: &ViewModel) -> serde_json::Value {
    match view_model.focus_element {
        crate::view_model::DashboardFocusState::DraftTask(index) => {
            let element = view_model
                .draft_cards
                .get(index)
                .map(|card| format!("{:?}", card.focus_element))
                .unwrap_or_else(|| "Unknown".to_string());
            serde_json::json!({
                "kind": "draft_task",
                "draft_index": index,
                "element": element,
            })
        }
        crate::view_model::DashboardFocusState::ExistingTask(index)
        | crate::view_model::DashboardFocusState::TaskCard(index) => {
            let task_id = view_model
                .task_cards
                .get(index)
                .and_then(|card| card.lock().ok().map(|card| card.id.clone()));
            serde_json::json!({
                "kind": "task_card",
                "task_index": index,
                "task_id": task_id,
            })
        }
        crate::view_model::DashboardFocusState::ModalElement => {
            serde_json::json!({"kind": "modal"})
        }
        crate::view_model::DashboardFocusState::FilterBarSeparator => {
            serde_json::json!({"kind": "filter_bar_separator"})
        }
        crate::view_model::DashboardFocusState::FilterBarLine => {
            serde_json::json!({"kind": "filter_bar"})
        }
        crate::view_model::DashboardFocusState::RepositoryButton => {
            serde_json::json!({"kind": "draft_action", "action": "repository"})
        }
        crate::view_model::DashboardFocusState::BranchButton => {
            serde_json::json!({"kind": "draft_action", "action": "branch"})
        }
        crate::view_model::DashboardFocusState::ModelButton => {
            serde_json::json!({"kind": "draft_action", "action": "agent"})
        }
        crate::view_model::DashboardFocusState::Filter(filter) => {
            serde_json::json!({
                "kind": "filter",
                "filter": format!("{:?}", filter),
            })
        }
    }
}

fn current_tmux_metadata() -> serde_json::Value {
    let socket_name = std::env::var("AH_TMUX_SOCKET")
        .unwrap_or_else(|_| ah_mux::tmux::DEFAULT_TMUX_SOCKET.to_string());
    let pane_id = ViewModel::current_tmux_pane_id();
    let mut session_name = None;
    let mut window_index = None;

    if let Some(ref pane_id) = pane_id {
        if let Ok(output) = ViewModel::tmux_command()
            .args([
                "display-message",
                "-pt",
                pane_id,
                "#{session_name}\t#{window_index}",
            ])
            .output()
        {
            if output.status.success() {
                let line = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let mut parts = line.splitn(2, '\t');
                session_name = parts.next().map(str::to_string).filter(|value| !value.is_empty());
                window_index = parts.next().and_then(|value| value.parse::<u16>().ok());
            }
        }
    }

    serde_json::json!({
        "socket_name": socket_name,
        "session_name": session_name,
        "window_index": window_index,
        "pane_id": pane_id,
    })
}

fn task_state_name(state: ah_domain_types::TaskState) -> &'static str {
    match state {
        ah_domain_types::TaskState::Draft => "draft",
        ah_domain_types::TaskState::Queued => "queued",
        ah_domain_types::TaskState::Provisioning => "provisioning",
        ah_domain_types::TaskState::Running => "running",
        ah_domain_types::TaskState::Pausing => "pausing",
        ah_domain_types::TaskState::Paused => "paused",
        ah_domain_types::TaskState::Resuming => "resuming",
        ah_domain_types::TaskState::Stopping => "stopping",
        ah_domain_types::TaskState::Stopped => "stopped",
        ah_domain_types::TaskState::Completed => "completed",
        ah_domain_types::TaskState::Failed => "failed",
        ah_domain_types::TaskState::Cancelled => "cancelled",
        ah_domain_types::TaskState::Merged => "merged",
    }
}

fn rect_contains(rect: ratatui::layout::Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && row >= rect.y
        && column < rect.x.saturating_add(rect.width)
        && row < rect.y.saturating_add(rect.height)
}

fn sync_mouse_capture_setting(
    applied_mouse_capture: &mut bool,
    desired_mouse_capture: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if *applied_mouse_capture == desired_mouse_capture {
        return Ok(());
    }

    terminal::set_mouse_capture_enabled(desired_mouse_capture)?;
    *applied_mouse_capture = desired_mouse_capture;
    Ok(())
}

fn reapply_mouse_capture_setting(
    applied_mouse_capture: &mut bool,
    desired_mouse_capture: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    terminal::set_mouse_capture_enabled(desired_mouse_capture)?;
    *applied_mouse_capture = desired_mouse_capture;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_key_parser_maps_ctrl_j_to_shift_enter() {
        let key = parse_automation_key_event("C-j").expect("parse ctrl+j");
        assert_eq!(key.code, KeyCode::Enter);
        assert_eq!(key.modifiers, KeyModifiers::SHIFT);
    }

    #[test]
    fn literal_key_parser_preserves_newlines_as_multiline_insertions() {
        let keys = parse_literal_key_events("hi\n").expect("parse literal");
        assert_eq!(keys.len(), 3);
        assert_eq!(
            keys[0],
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::empty())
        );
        assert_eq!(
            keys[1],
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::empty())
        );
        assert_eq!(keys[2], KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    }

    #[test]
    fn automation_slug_normalizes_modal_option_labels() {
        assert_eq!(
            automation_slug("  GPT-5.2 Codex (medium thinking)  "),
            "gpt-5-2-codex-medium-thinking"
        );
    }

    #[test]
    fn launch_options_field_target_ids_are_stable_and_descriptive() {
        assert_eq!(
            launch_options_field_target_id(1),
            "modal-field:launch_options:1:sandbox-profile"
        );
        assert_eq!(
            launch_options_field_target_id(3),
            "modal-field:launch_options:3:fs-snapshots"
        );
        assert_eq!(
            launch_options_field_target_id(27),
            "modal-field:launch_options:27:fleet"
        );
    }

    #[test]
    fn settings_tab_target_ids_use_tab_names() {
        assert_eq!(
            settings_tab_target_id(0).as_deref(),
            Some("modal-tab:settings:0:general")
        );
        assert_eq!(
            settings_tab_target_id(2).as_deref(),
            Some("modal-tab:settings:2:agent-settings")
        );
    }

    #[test]
    fn automation_task_actions_group_by_task_id() {
        let rect = ratatui::layout::Rect::new(0, 0, 1, 1);
        let targets = vec![
            AutomationTarget {
                id: "task-card:task-a".to_string(),
                rect,
                action: MouseAction::SelectCard(1),
            },
            AutomationTarget {
                id: "task-action:task-a:open".to_string(),
                rect,
                action: MouseAction::OpenTaskWindow(0),
            },
            AutomationTarget {
                id: "task-action:task-a:info".to_string(),
                rect,
                action: MouseAction::OpenTaskInfo(0),
            },
            AutomationTarget {
                id: "task-action:task-b:clear".to_string(),
                rect,
                action: MouseAction::DeleteTask(1),
            },
        ];

        let grouped = automation_task_actions_by_id(&targets);
        assert_eq!(
            grouped.get("task-a").map(|actions| actions.iter().cloned().collect::<Vec<_>>()),
            Some(vec!["info".to_string(), "open".to_string()])
        );
        assert_eq!(
            grouped.get("task-b").map(|actions| actions.iter().cloned().collect::<Vec<_>>()),
            Some(vec!["clear".to_string()])
        );
    }

    #[test]
    fn automation_visible_task_card_ids_ignore_offscreen_task_actions() {
        let rect = ratatui::layout::Rect::new(0, 0, 1, 1);
        let targets = vec![
            AutomationTarget {
                id: "task-card:task-a".to_string(),
                rect,
                action: MouseAction::SelectCard(1),
            },
            AutomationTarget {
                id: "task-action:task-a:open".to_string(),
                rect,
                action: MouseAction::OpenTaskWindow(0),
            },
            AutomationTarget {
                id: "task-action:task-b:open".to_string(),
                rect,
                action: MouseAction::OpenTaskWindow(1),
            },
        ];

        let visible = automation_visible_task_card_ids(&targets);
        assert!(visible.contains("task-a"));
        assert!(!visible.contains("task-b"));
    }
}
