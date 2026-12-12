// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dashboard Loop - Main application event loop and rendering
//!
//! This module contains the main event loop and rendering logic for the TUI dashboard.
//! It handles user input, updates the view model, and renders the UI.
//! Dependencies are injected, making this module independent of specific service implementations.

use ah_process_output::ReliableOutput;
use crossbeam_channel as chan;
use crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::{
    mem::ManuallyDrop,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use tracing::{debug, error, warn};

use crate::{
    Theme, ViewCache, terminal,
    view::{
        self, HitTestRegistry, TuiDependencies, header, modals, plugin_feed::PluginSurfaceFeed,
    },
    view_model::{
        MouseAction, Msg as ViewModelMsg, ViewModel,
        extensions_defaults::{ExtensionsApi, extras_refresh, perform_extras_edits},
        input::InputState,
        settings_dialog::{SettingsDialogState, SettingsTab},
        team_management::{TeamApi, perform_team_intent, teams_refresh},
    },
};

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

    let tui_config = deps.tui_config.clone();
    let session_launcher = deps.session_launcher.clone();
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

    if let Some(launcher) = session_launcher {
        view_model.set_session_launcher(launcher);
    }
    if let Some(source) = deps.account_limits.clone() {
        view_model.set_account_limits_source(source);
    }
    // A.10a: tell the server whether the user is at this terminal, for as
    // long as the dashboard runs (dropped, and so withdrawn, on exit).
    let attention = deps
        .inbox
        .as_ref()
        .and_then(|source| source.attention_api())
        .map(crate::attention::AttentionReporter::spawn);
    if let Some(source) = deps.inbox.clone() {
        view_model.set_inbox_source(source);
    }
    if let Some(source) = deps.account_picker.clone() {
        view_model.set_account_picker_source(source);
    }
    // M11: targets the daemon sends this dashboard as the user's primary one
    // (`agent-harbor://…?surface=tui`). They arrive on a tokio channel and
    // enter the loop as messages, like every other asynchronous result.
    if let Some(mut targets) = deps.open_targets {
        let tx = tx_ui.clone();
        tokio::spawn(async move {
            while let Some(target) = targets.recv().await {
                if tx.send(ViewModelMsg::OpenTarget(target)).is_err() {
                    return;
                }
            }
        });
    }

    // Start background loading of workspace data
    view_model.start_background_loading();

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

    // Load initial tasks to populate the UI
    view_model.load_initial_tasks().await?;
    if let Err(error) = sync_mouse_capture_setting(
        &mut applied_mouse_capture,
        view_model.settings.mouse_enabled(),
    ) {
        error!("Failed to apply initial mouse capture setting: {}", error);
    }

    // Clean up any orphaned tmux windows/sessions from previously crashed dashboard processes.
    // This is idempotent — if nothing is orphaned the calls are harmless no-ops.
    ViewModel::best_effort_kill_all_ah_tmux_windows();
    ViewModel::best_effort_kill_all_ah_tmux_sessions();

    // Experimental Plugin Framework (X8b): behind `experimental.plugins`, subscribe
    // to the running plugin host's live TUI panel + slot feed (served by the
    // ah-rest-server the dashboard already talks to on `/api/v1/plugin/tui-frames`;
    // X8a spawns + supervises that host). As frames arrive the Analytics screen's
    // plugin surface auto-populates. `None` on the default product (flag off or no
    // server address configured) so the dashboard is byte-identical.
    let plugin_feed = resolve_plugin_feed();

    // Commercial team-management (Org-Team OT7): resolve the live `TeamApi` seam
    // + acting org so the Settings dialog's Teams tab lists/edits teams against
    // the running platform. `None` when there is no remote server / org
    // configured (a purely-local TUI), which gates the tab to its notice. The
    // env-based resolution mirrors `resolve_plugin_feed` above (the loop holds
    // only an `Arc<dyn TaskManager>`, not a `RestClient`).
    let team_ctx = resolve_team_context();

    // Extensions defaults (EX17): resolve the live `ExtensionsApi` seam + acting org so the
    // Settings dialog's Extensions tab loads + persists per-scope defaults against the
    // running server. `None` (no remote server / org) gates the tab to its notice.
    // The env-based resolution shares `resolve_rest_context` with the Teams tab.
    let extras_ctx = resolve_extras_context();

    // Experimental Plugin Framework (X9a): a gated integration-test seam that opens
    // the Analytics screen at startup so the live plugin surface auto-populates
    // without the test having to time a `Ctrl+G` keystroke against dashboard
    // startup. (Keystrokes DO arrive through the test PTY —
    // `dashboard_integration_tests::e2e_tui_analytics_screen_from_dashboard` opens
    // this same screen with a real `Ctrl+G` — but the first key event can sit in
    // `rx_ev` for tens of seconds while `start_background_loading` keeps the
    // `select_biased!`-preferred `rx_ui` arm busy, which is a race no plugin test
    // should have to carry.) It fires ONLY when the plugin feed is active (so
    // `experimental.plugins` is on AND a host address is configured) AND
    // `AH_TUI_OPEN_ANALYTICS_ON_START` is explicitly set — a var no real
    // deployment sets — so the default product is byte-identical. Once open, the
    // loop's normal tick arm pumps the SAME live feed with NO changes.
    maybe_open_analytics_on_start(&mut view_model, &plugin_feed);

    // Create channels for event handling
    let (tx_ev, rx_ev) = chan::unbounded::<Event>();

    // Use coalescing tick channel that never builds a backlog
    let rx_tick = chan::tick(Duration::from_millis(16));

    // Event reader thread: reads crossterm events from the terminal and forwards
    // them to the main loop via the `tx_ev` channel.
    //
    // This thread works under a test PTY. An earlier note here claimed the
    // opposite — that `crossterm::event::read()` "hangs in PTY environments" on
    // every backend — and four `dashboard_integration_tests` cases were
    // `#[ignore]`d on that basis. It is not true, and all four now run:
    // `e2e_tui_analytics_screen_from_dashboard` drives this loop with a real
    // `Ctrl+G` and `Esc` through an expectrl PTY, and `ds011_draft_card_text_entry`
    // types into the draft textarea. What those cases were actually hitting is a
    // latency, not a hang: the first frame is painted from the tick arm while
    // `start_background_loading` is still probing the local agent catalog, and
    // `select_biased!` below prefers `rx_ui` over `rx_ev`, so a key event queued
    // during that window is not drained until the loading traffic stops. The
    // events are never lost, only late.
    //
    // MEASURED (three runs, `AH_TUI_TRACE_LOG`, host at load average 10-16): the
    // gap between "Starting background agent loading" and the first "Key event
    // received in dashboard" is 3.46-3.73 s, and the end-to-end echo is 4.0-4.4 s
    // for a keystroke and ~6.1 s for a mouse click. An earlier note here put this
    // at "~30 s on a loaded host"; that did not reproduce in any run, and the
    // corrected figures are recorded in
    // `dashboard_integration_tests::DASHBOARD_INPUT_ECHO_BUDGET`, which now
    // asserts them so a regression is named rather than absorbed. The starvation
    // is real but second-scale — a latency worth fixing (the `rx_ui` preference
    // is unconditional), not a hang.
    //
    // Separately, crossterm 0.28's Unix source can genuinely wedge, but only on a
    // *blocking* tty it did not open itself: `try_read`
    // (`event/source/unix/mio.rs`) loops `read()` until `WouldBlock`, which a
    // blocking fd never returns, so a partial escape sequence parks the thread
    // inside `read(2)`. That is a hazard for in-process harnesses that `dup2` a
    // PTY slave onto `STDIN_FILENO` — see the `O_NONBLOCK` note in
    // `tests/pty_input_integration_tests.rs` — not for this loop, whose stdin is
    // the terminal the process was started on.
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

        // PF-AREQ3 (`specs/Plugin-Framework.md` § Box size): tell the host each
        // plugin panel's real box, the content rect the last frame drew it into,
        // once after its first frame and again whenever a frame changed it (a
        // terminal resize included). It runs on every iteration, and the tick
        // makes one every 16 ms, so a changed box is sent within a tick of the
        // frame that changed it; an unchanged one is never resent.
        if let Some(feed) = &plugin_feed {
            if let Some(scr) = view_model.analytics_screen.as_mut() {
                feed.report_boxes(scr);
            }
        }

        // Use biased select to prefer input events over ticks
        chan::select_biased! {
            recv(rx_ui) -> msg => {
                let msg = match msg {
                    Ok(m) => m,
                    Err(_) => break,
                };

                if let Err(error) = view_model.update(msg) {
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

                refresh_ui(&mut view_model, &mut terminal, &mut view_cache, &mut hit_registry, &theme)?;
            }
            recv(rx_ev) -> msg => {
                let event = match msg {
                    Ok(e) => e,
                    Err(_) => break,
                };

                if let Some(reporter) = &attention {
                    match &event {
                        Event::FocusGained => reporter.focus(true),
                        Event::FocusLost => reporter.focus(false),
                        Event::Key(_) | Event::Mouse(_) | Event::Paste(_) => reporter.input(),
                        _ => {}
                    }
                }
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
                            if let Err(err) = sync_mouse_capture_setting(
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
                                if let Err(err) = sync_mouse_capture_setting(
                                    &mut applied_mouse_capture,
                                    view_model.settings.mouse_enabled(),
                                ) {
                                    error!("Failed to re-enable mouse capture after handoff clear: {err}");
                                }
                                view_model.status_bar.error_message = None;
                                view_model.status_bar.status_message =
                                    Some(crate::l10n::tr(&ah_l10n::t!("Mouse capture re-enabled")));
                                view_model.needs_redraw = true;
                                refresh_ui(
                                    &mut view_model,
                                    &mut terminal,
                                    &mut view_cache,
                                    &mut hit_registry,
                                    &theme,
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
                                crate::l10n::tr(&ah_l10n::t!("Mouse capture enabled"))
                            } else {
                                crate::l10n::tr(&ah_l10n::t!(
                                    "Mouse capture disabled (tmux scroll/select enabled)"
                                ))
                            });
                            view_model.needs_redraw = true;
                            refresh_ui(
                                &mut view_model,
                                &mut terminal,
                                &mut view_cache,
                                &mut hit_registry,
                                &theme,
                            )?;
                            continue;
                        }

                        // Session-Analytics M5: while the Analytics screen is
                        // open it captures keys (Esc closes, arrows switch
                        // scope tabs). Ctrl+G opens it from the dashboard
                        // (the header "Analytics" action).
                        if view_model.analytics_open() {
                            // X8b: route the focused key to the live plugin panel
                            // (contribution/event, surface tui) before the Analytics
                            // screen consumes it for tab-switch/close.
                            if let Some(feed) = &plugin_feed {
                                if let Some(key_str) = keycode_to_feed_key(processed_key.code) {
                                    if let Some(scr) = view_model.analytics_screen.as_ref() {
                                        feed.route_key(scr, &key_str);
                                    }
                                }
                            }
                            view_model.handle_analytics_key(processed_key.code);
                            // X8b: drain any frames the key round-trip produced.
                            if let Some(feed) = &plugin_feed {
                                if let Some(scr) = view_model.analytics_screen.as_mut() {
                                    if feed.apply_pending(scr) {
                                        view_model.needs_redraw = true;
                                    }
                                }
                            }
                            refresh_ui(
                                &mut view_model,
                                &mut terminal,
                                &mut view_cache,
                                &mut hit_registry,
                                &theme,
                            )?;
                            continue;
                        }
                        if processed_key.code == KeyCode::Char('g')
                            && processed_key
                                .modifiers
                                .contains(crossterm::event::KeyModifiers::CONTROL)
                        {
                            let screen = crate::view_model::AnalyticsViewModel::from_rollup(
                                &ah_analytics::AnalyticsStore::new(),
                                None,
                                None,
                                ah_analytics::SnapshotFootprintInput::default(),
                            );
                            view_model.open_analytics(screen);
                            // X8b: attach + populate the plugin surface from the live
                            // host feed (behind the flag). The surface stays `None`
                            // until a real frame arrives — never a test-set frame.
                            if let Some(feed) = &plugin_feed {
                                if let Some(scr) = view_model.analytics_screen.as_mut() {
                                    feed.apply_pending(scr);
                                }
                            }
                            refresh_ui(
                                &mut view_model,
                                &mut terminal,
                                &mut view_cache,
                                &mut hit_registry,
                                &theme,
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

                        // OT7: drive the Settings dialog's Teams tab against the live
                        // platform. If the key opened/entered the Teams tab, this lists
                        // teams; if a keybinding produced an admin `TeamIntent`, this
                        // performs it via the `TeamApi` seam and refreshes the model. A
                        // no-op for every non-Teams key. Degrades to the gated notice
                        // when there is no live team context.
                        if drive_settings_teams_tab(&mut view_model, team_ctx.as_ref()).await {
                            view_model.needs_redraw = true;
                        }

                        // EX17: drive the Settings dialog's Extensions tab against the
                        // live server — mirror of the Teams-tab drive above. Loads
                        // the per-scope defaults on first show and persists any
                        // accumulated fragment edits; a no-op for non-Extensions keys.
                        if drive_settings_extras_tab(&mut view_model, extras_ctx.as_ref()).await {
                            view_model.needs_redraw = true;
                        }

                        refresh_ui(&mut view_model, &mut terminal, &mut view_cache, &mut hit_registry, &theme)?;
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
                            if let Err(err) = sync_mouse_capture_setting(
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

                            refresh_ui(&mut view_model, &mut terminal, &mut view_cache, &mut hit_registry, &theme)?;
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
                        refresh_ui(&mut view_model, &mut terminal, &mut view_cache, &mut hit_registry, &theme)?;
                    }
                    Event::Resize(_width, _height) => {
                        let _ = terminal.autoresize();
                        // The plugin panels' new boxes are reported after the
                        // frame drawn below (`report_boxes` at the top of the
                        // loop), from the layout that frame actually used.
                        // Force full terminal clear on resize: layout changes can leave
                        // stale cells in regions no longer covered by any widget.
                        view_model.needs_full_clear = true;
                        view_model.needs_redraw = true;
                        refresh_ui(&mut view_model, &mut terminal, &mut view_cache, &mut hit_registry, &theme)?;
                    }
                    _ => {}
                }
            }
            recv(rx_tick) -> _ => {
                // If we handed off mouse to tmux for an agent pane, proactively re-enable
                // mouse capture once the pane is active again OR after a short timeout.
                if view_model.is_dashboard_mouse_handoff_suspended()
                    && (ViewModel::is_current_tmux_pane_active()
                        || view_model.dashboard_mouse_handoff_elapsed(std::time::Duration::from_millis(150)))
                    && view_model.clear_dashboard_mouse_handoff_suspension()
                {
                    if let Err(err) = sync_mouse_capture_setting(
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
                    )?;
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

                // X8b: pump the live plugin feed into the open Analytics screen so a
                // running dashboard auto-populates its plugin surface as frames arrive.
                if let Some(feed) = &plugin_feed {
                    let changed = view_model
                        .analytics_screen
                        .as_mut()
                        .map(|scr| feed.apply_pending(scr))
                        .unwrap_or(false);
                    if changed {
                        view_model.needs_redraw = true;
                    }
                }

                // OT7: lazily list the Teams tab's teams once the tab is shown,
                // covering entry paths that don't run the key arm (e.g. a mouse
                // click on the tab). Cheap after the first sync — it returns
                // immediately once loaded and no admin intent is pending.
                if drive_settings_teams_tab(&mut view_model, team_ctx.as_ref()).await {
                    view_model.needs_redraw = true;
                }

                // EX17: lazily load the Extensions tab's per-scope defaults once the tab
                // is shown, covering entry paths that don't run the key arm (e.g. a
                // mouse click on the tab). Cheap after the first sync.
                if drive_settings_extras_tab(&mut view_model, extras_ctx.as_ref()).await {
                    view_model.needs_redraw = true;
                }

                if view_model.take_exit_request() {
                    break;
                }

                refresh_ui(&mut view_model, &mut terminal, &mut view_cache, &mut hit_registry, &theme)?;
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
            .reliable_output()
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
                // A `terminal` theme's dim roles (TCT-AREQ2).
                $theme.finish_frame(frame.buffer_mut());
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

    Ok(())
}

/// Resolve the experimental plugin surface feed (X8b). Returns `Some` only when
/// `experimental.plugins` is on AND a plugin-host server address is configured, so
/// the default product (and any deployment without the flag) never attaches a
/// plugin surface and renders byte-identically.
///
/// The gate mirrors `ah-rest-server`'s `plugin_frames_enabled`: the
/// `AH_EXPERIMENTAL_PLUGINS` env override is authoritative. The server address is
/// read from `AH_PLUGIN_TUI_FRAMES_ADDR` (`host:port`) — the deployed launcher
/// points this at the same `ah-rest-server` the TUI already talks to.
fn resolve_plugin_feed() -> Option<PluginSurfaceFeed> {
    let enabled = std::env::var("AH_EXPERIMENTAL_PLUGINS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !enabled {
        return None;
    }
    let addr = std::env::var("AH_PLUGIN_TUI_FRAMES_ADDR").ok()?;
    let addr: std::net::SocketAddr = addr.parse().ok()?;
    // The viewer's tenant, mirroring how the addr is read: the deployed launcher
    // that points the TUI at the shared `ah-rest-server` also sets the viewer's
    // tenant here, so per-tenant deployments route this dashboard's frames to the
    // right channel. Unset ⇒ `None` ⇒ the `X-AH-Tenant` header is omitted entirely
    // (byte-identical to the single-tenant/default path).
    let tenant = std::env::var("AH_PLUGIN_TENANT").ok().filter(|t| !t.is_empty());
    Some(PluginSurfaceFeed::connect(addr, tenant))
}

/// Live team-management context for the Settings dialog's Teams tab (Org-Team
/// OT7): the injectable [`TeamApi`] seam (backed by `ah_rest_client::RestClient`
/// in production, a fake in tests) plus the acting org id. `None` gates the tab
/// to its unavailable notice.
pub struct TeamContext {
    /// The async REST seam the Teams tab drives (list / create / rename / delete
    /// / add-member / change-role / remove-member).
    pub api: Arc<dyn TeamApi>,
    /// The acting org id every team call scopes to (`AH_PLATFORM_ORG`).
    pub org: String,
}

/// Resolve the live [`TeamContext`] for the Teams tab from the environment,
/// mirroring how `resolve_plugin_feed` resolves the plugin surface from env: the
/// dashboard loop holds only an `Arc<dyn TaskManager>`, not a `RestClient`, so it
/// rebuilds a client from the same canonical env the REST-backed `ah` commands
/// use — the base URL (`AH_REMOTE_SERVER` / `AH_REST_BASE_URL`), the acting org
/// (`AH_PLATFORM_ORG`, as `ah team` resolves it), and the API key (`AH_API_KEY`).
/// Returns `None` (⇒ gated notice) whenever the base URL or org is absent (a
/// purely-local TUI with no platform), so the default product is unaffected.
fn resolve_team_context() -> Option<TeamContext> {
    let (client, org) = resolve_rest_context()?;
    Some(TeamContext {
        api: Arc::new(client),
        org,
    })
}

/// The single env-based resolution shared by the Settings dialog's live tabs
/// (Teams OT7 + Extensions EX17): the dashboard loop holds only an `Arc<dyn
/// TaskManager>`, not a `RestClient`, so it rebuilds one from the same canonical
/// env the REST-backed `ah` commands use — the base URL (`AH_REMOTE_SERVER` /
/// `AH_REST_BASE_URL`), the acting org (`AH_PLATFORM_ORG`) and the API key
/// (`AH_API_KEY`). Returns `None` (⇒ gated notice on the tabs) whenever the base
/// URL or org is absent (a purely-local TUI with no platform), so the default
/// product is unaffected. The returned `RestClient` implements BOTH the `TeamApi`
/// and `ExtensionsApi` seams.
fn resolve_rest_context() -> Option<(ah_rest_client::RestClient, String)> {
    let base_url = std::env::var("AH_REMOTE_SERVER")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("AH_REST_BASE_URL").ok().filter(|s| !s.trim().is_empty()))?;
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return None;
    }
    let org = std::env::var("AH_PLATFORM_ORG").ok().filter(|s| !s.trim().is_empty())?;

    let auth = match ah_proc_contain::server_secrets::var("AH_API_KEY")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        Some(key) => ah_rest_client::AuthConfig::with_api_key(key),
        None => ah_rest_client::AuthConfig::default(),
    };
    let client = ah_rest_client::RestClient::from_url(&base_url, auth).ok()?;
    Some((client, org))
}

/// Live Extensions-defaults context for the Settings dialog's Extensions tab (EX17): the
/// injectable [`ExtensionsApi`] seam (backed by `ah_rest_client::RestClient` in
/// production, a fake in tests) plus the acting org id. `None` gates the tab to its
/// unavailable notice. Mirrors [`TeamContext`]; the `RestClient` resolved by
/// [`resolve_rest_context`] implements both seams.
pub struct ExtensionsContext {
    /// The async REST seam the Extensions tab drives (get / set extra defaults).
    pub api: Arc<dyn ExtensionsApi>,
    /// The acting org id. The `/extensions/defaults` endpoint derives the org from the
    /// authenticated context, so this is informational parity with `TeamContext`
    /// (and the anchor for a future finer scope key).
    pub org: String,
}

/// Resolve the live [`ExtensionsContext`] for the Extensions tab from the same env as the
/// Teams tab (see [`resolve_rest_context`]). Returns `None` (⇒ gated notice)
/// whenever there is no remote server / org configured.
fn resolve_extras_context() -> Option<ExtensionsContext> {
    let (client, org) = resolve_rest_context()?;
    Some(ExtensionsContext {
        api: Arc::new(client),
        org,
    })
}

/// Drive the Settings dialog's Teams tab (Org-Team OT7) against the live server.
/// This is the single entry point the dashboard loop calls after each key event
/// and on tick while the Settings modal is open; it is the same function tests
/// exercise, so the loop's live dispatch is verified without a real terminal.
///
/// A no-op (returns `false`) unless the Settings dialog is open on the Teams tab.
/// Otherwise it either performs a pending admin [`TeamIntent`] (produced by a
/// keybinding) or lazily lists teams the first time the tab is shown, refreshing
/// the model and returning `true` when something changed (the caller redraws).
pub async fn drive_settings_teams_tab(
    view_model: &mut ViewModel,
    team_ctx: Option<&TeamContext>,
) -> bool {
    let Some(dialog) = view_model.settings_dialog.as_mut() else {
        return false;
    };
    drive_teams_tab_dialog(dialog, team_ctx).await
}

/// The Teams-tab dispatch for a single [`SettingsDialogState`], factored out of
/// [`drive_settings_teams_tab`] so it is directly testable (the dashboard loop
/// only adds the `view_model.settings_dialog` lookup around it). Mirrors the
/// Share popup's synchronous-key / async-apply split: key handling produced a
/// [`crate::view_model::team_management::TeamIntent`]; here we run it via the
/// seam and refresh, degrading to the gated notice when there is no live server.
pub async fn drive_teams_tab_dialog(
    dialog: &mut SettingsDialogState,
    team_ctx: Option<&TeamContext>,
) -> bool {
    if dialog.active_tab != SettingsTab::Teams {
        return false;
    }

    // A keybinding just produced an admin action — perform it first.
    if let Some(intent) = dialog.take_pending_team_intent() {
        dialog.teams_synced = true;
        match team_ctx {
            Some(ctx) => {
                dialog.teams.org = Some(ctx.org.clone());
                perform_team_intent(&mut dialog.teams, ctx.api.as_ref(), intent).await;
            }
            None => dialog.teams.apply_gated(),
        }
        return true;
    }

    // Lazily list teams the first time the tab is shown (reset on every tab
    // switch by `next_tab`/`previous_tab`, so re-entering re-fetches).
    if !dialog.teams_synced {
        dialog.teams_synced = true;
        match team_ctx {
            Some(ctx) => {
                dialog.teams.org = Some(ctx.org.clone());
                teams_refresh(&mut dialog.teams, ctx.api.as_ref()).await;
            }
            None => dialog.teams.apply_gated(),
        }
        return true;
    }

    false
}

/// Drive the Settings dialog's Extensions tab (EX17) against the live server — the
/// Extensions analog of [`drive_settings_teams_tab`]. Called by the dashboard loop
/// after each key event and on tick while the Settings modal is open; a no-op
/// unless the dialog is open on the Extensions tab.
pub async fn drive_settings_extras_tab(
    view_model: &mut ViewModel,
    extras_ctx: Option<&ExtensionsContext>,
) -> bool {
    let Some(dialog) = view_model.settings_dialog.as_mut() else {
        return false;
    };
    drive_extras_tab_dialog(dialog, extras_ctx).await
}

/// The Extensions-tab dispatch for a single [`SettingsDialogState`], factored out of
/// [`drive_settings_extras_tab`] so it is directly testable (the dashboard loop
/// only adds the `view_model.settings_dialog` lookup around it). Mirrors
/// [`drive_teams_tab_dialog`]: key handling accumulated the `extensions.<name>.enabled`
/// / `.options.<key>` fragment projection; here we drain it into a structured PUT
/// and reload, or lazily load the effective set the first time the tab is shown,
/// degrading to the gated notice when there is no live server.
///
/// The scope is `org` by default; a finer workspace/repo scope is not yet
/// resolvable from the TUI (there is no numeric workspace/repo id in the dashboard
/// loop context), so the loop always drives the org tier.
pub async fn drive_extras_tab_dialog(
    dialog: &mut SettingsDialogState,
    extras_ctx: Option<&ExtensionsContext>,
) -> bool {
    if dialog.active_tab != SettingsTab::Extensions {
        return false;
    }

    // A keybinding just accumulated fragment edits — persist them first.
    if let Some(intent) = dialog.take_pending_extras_intent() {
        dialog.extras_synced = true;
        match extras_ctx {
            Some(ctx) => perform_extras_edits(&mut dialog.extras, ctx.api.as_ref(), intent).await,
            None => dialog.extras.apply_gated(),
        }
        return true;
    }

    // Lazily load the effective set the first time the tab is shown (reset on every
    // tab switch by `next_tab`/`previous_tab`, so re-entering re-fetches).
    if !dialog.extras_synced {
        dialog.extras_synced = true;
        match extras_ctx {
            Some(ctx) => extras_refresh(&mut dialog.extras, ctx.api.as_ref()).await,
            None => dialog.extras.apply_gated(),
        }
        return true;
    }

    false
}

/// Open the Analytics screen at startup and attach the live plugin surface — a
/// gated integration-test seam (X9a). No-op unless the live plugin feed is active
/// (`experimental.plugins` on + a host address configured) AND the explicit
/// `AH_TUI_OPEN_ANALYTICS_ON_START` env var is set, so the default product is
/// byte-identical. Lets a real `run_dashboard` loop be driven under a PTY where
/// keystroke delivery (Ctrl+G) is unavailable; the loop's normal tick arm then
/// pumps the same live feed unchanged.
fn maybe_open_analytics_on_start(
    view_model: &mut ViewModel,
    plugin_feed: &Option<PluginSurfaceFeed>,
) {
    let Some(feed) = plugin_feed else {
        return;
    };
    let requested = std::env::var("AH_TUI_OPEN_ANALYTICS_ON_START")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !requested {
        return;
    }
    let screen = crate::view_model::AnalyticsViewModel::from_rollup(
        &ah_analytics::AnalyticsStore::new(),
        None,
        None,
        ah_analytics::SnapshotFootprintInput::default(),
    );
    view_model.open_analytics(screen);
    if let Some(scr) = view_model.analytics_screen.as_mut() {
        feed.apply_pending(scr);
    }
}

/// Map a crossterm key to the string the plugin panel container's `handle_key`
/// forwards to the focused contribution (X8b key round-trip). `None` for keys the
/// Analytics screen reserves for itself (Esc/close).
fn keycode_to_feed_key(code: KeyCode) -> Option<String> {
    match code {
        KeyCode::Esc => None,
        KeyCode::Enter => Some("Enter".to_string()),
        KeyCode::Tab => Some("Tab".to_string()),
        KeyCode::BackTab => Some("BackTab".to_string()),
        KeyCode::Up => Some("Up".to_string()),
        KeyCode::Down => Some("Down".to_string()),
        KeyCode::Left => Some("Left".to_string()),
        KeyCode::Right => Some("Right".to_string()),
        KeyCode::Char(c) => Some(c.to_string()),
        _ => None,
    }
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
