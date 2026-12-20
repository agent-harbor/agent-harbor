// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Live Ratatui viewer for terminal recordings
//
// This module implements the live TUI viewer that renders directly from a vt100::Parser,
// providing real-time display of terminal sessions with scroll, navigation, and instruction
// overlay capabilities.
//
// See: specs/ah-agent-record.md section 6 for complete specification

use crate::session_viewer_deps::AgentSessionDependencies;
use crate::settings::KeyboardOperation;
use crate::settings::Settings;
use crate::terminal::{self, TerminalConfig};
use crate::theme::Theme;
use crate::view::HitTestRegistry;
use crate::view::session_viewer::render_session_viewer;
use crate::view_model::autocomplete::AutocompleteDependencies;
use crate::view_model::session_viewer_model::{
    SESSION_VIEWER_MODE, SessionViewerMode, SessionViewerMouseAction, SessionViewerMsg,
    SessionViewerViewModel,
};
use ah_core::TaskManager;
use ah_domain_types::AgentSoftware;
use ah_recorder::TerminalState;
use ah_repo;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, MouseEvent};
use ratatui::{Frame, Terminal, backend::CrosstermBackend};
use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tracing::debug;

/// Viewer configuration
#[derive(Debug, Clone)]
pub struct ViewerConfig {
    /// Full terminal size available to the viewer
    pub terminal_cols: u16,
    pub terminal_rows: u16,
    /// Scrollback buffer size (lines)
    pub scrollback: usize,
    /// Whether this viewer is in replay mode (vs live recording)
    pub is_replay_mode: bool,
}

pub(crate) fn default_autocomplete_dependencies() -> Arc<AutocompleteDependencies> {
    let settings = Settings::from_config().unwrap_or_else(|_| Settings::default());

    // A viewer outside any repository (`ah session view` run from `~`) still
    // views the session: repository-backed suggestions are a convenience, not
    // a precondition, so their absence must not be a panic.
    let deps = ah_repo::VcsRepo::new(".")
        .ok()
        .and_then(|repo| AutocompleteDependencies::from_vcs_repo(repo, settings.clone()).ok())
        .unwrap_or_else(|| {
            debug!("viewer is not inside a repository; autocomplete has no workspace files");
            AutocompleteDependencies::without_repository(settings)
        });

    Arc::new(deps)
}

pub fn build_session_viewer_view_model(
    recording_terminal_state: Rc<RefCell<TerminalState>>,
    config: &ViewerConfig,
    autocomplete_dependencies: Option<Arc<AutocompleteDependencies>>,
    theme: &Theme,
) -> SessionViewerViewModel {
    let deps = autocomplete_dependencies.unwrap_or_else(default_autocomplete_dependencies);

    let session_mode = if config.is_replay_mode {
        SessionViewerMode::SessionReview
    } else {
        SessionViewerMode::LiveRecording
    };

    let task_entry =
        SessionViewerViewModel::build_task_entry_view_model(&deps, "session-viewer", None, theme);

    let mut view_model = SessionViewerViewModel::new(
        task_entry,
        recording_terminal_state,
        config.terminal_cols,
        config.terminal_rows,
        deps,
        session_mode,
        theme.clone(),
    );

    if session_mode == SessionViewerMode::LiveRecording {
        view_model.hide_task_entry();
    }

    view_model
}

/// Build a ready-to-run event loop using dependency injection.
pub fn viewer_event_loop_from_dependencies(
    deps: AgentSessionDependencies,
) -> io::Result<ViewerEventLoop> {
    let vm = build_session_viewer_view_model(
        deps.recording_terminal_state,
        &deps.viewer_config,
        deps.autocomplete,
        &deps.theme,
    );
    ViewerEventLoop::new_with_config(
        vm,
        deps.viewer_config,
        deps.task_manager,
        deps.terminal_config,
        deps.theme,
    )
}

pub fn update_row_metadata_with_autofollow(
    view_model: &mut SessionViewerViewModel,
    _config: &ViewerConfig,
) {
    let viewport = view_model.display_rows() as usize;
    let total = view_model.total_rows();

    // Keep scroll_offset synchronized with total_rows when auto-following.
    // This ensures the status bar shows the correct scroll position and
    // that any user interaction (e.g., scroll up) starts from the true bottom.
    // Auto-follow is suppressed when task entry is visible (editing mode).
    if view_model.auto_follow && !view_model.task_entry_visible {
        view_model.scroll_to_bottom(viewport);
    } else if !view_model.auto_follow && !view_model.task_entry_visible {
        // Re-engage auto_follow when content has grown and the user was near
        // the bottom at the time of the last check.
        //
        // This handles the "Codex overscroll" scenario:
        //   1. User accidentally scrolls mouse wheel (tmux sends Ctrl+Up)
        //   2. Session viewer scrolls up 3 lines, sets auto_follow=false
        //   3. Codex TUI redraws add frames to virtual scrollback, growing
        //      total_rows rapidly
        //   4. scroll_offset stays fixed → view drifts far from the bottom
        //
        // By checking whether the user's last-visible line was near the old
        // total, we can detect that the scroll-up was small and snap back
        // when new content arrives. Larger scroll actions (Page Up, Home)
        // are not affected because they move further from the bottom.
        let prev_total = view_model.prev_total_rows;
        if total > prev_total && prev_total > 0 {
            // If auto-follow was disabled by tmux wheel scrolling while we were
            // previously following, treat it as a "soft detach" and snap back
            // as soon as we observe content growth. This prevents trackpad
            // inertia from pushing the viewer far away from the bottom while
            // the agent continues rendering new frames below.
            if view_model.auto_follow_suspended_by_wheel {
                tracing::debug!(
                    scroll_offset = view_model.scroll_offset.as_usize(),
                    prev_total,
                    total,
                    "Re-engaging auto_follow after wheel-detach when content grew"
                );
                view_model.scroll_to_bottom(viewport);
            } else {
                let last_visible = view_model.scroll_offset.as_usize().saturating_add(viewport);

                // Threshold: re-engage if the user was within a small distance of
                // the old bottom.
                //
                // The threshold is dynamic to tolerate trackpad inertia (which can
                // emit many Ctrl+Up wheel events rapidly) while still preserving
                // intentional "Page Up" navigation:
                // - Never allow the threshold to reach the viewport height. Page Up
                //   moves ~viewport_height lines; keeping threshold <= viewport-1
                //   guarantees Page Up won't be auto-snapped back to bottom.
                // - Cap the threshold so very tall terminals don't treat large
                //   scrolls as accidental.
                const MAX_NEAR_BOTTOM_THRESHOLD: usize = 60;
                let near_bottom_threshold =
                    viewport.saturating_sub(1).min(MAX_NEAR_BOTTOM_THRESHOLD);

                if last_visible.saturating_add(near_bottom_threshold) >= prev_total {
                    tracing::debug!(
                        scroll_offset = view_model.scroll_offset.as_usize(),
                        last_visible,
                        near_bottom_threshold,
                        prev_total,
                        total,
                        "Re-engaging auto_follow: user was near bottom when content grew"
                    );
                    view_model.scroll_to_bottom(viewport);
                }
            }
        }
    }

    view_model.prev_total_rows = total;
}

pub(crate) fn render_view_frame(
    frame: &mut Frame,
    view_model: &mut SessionViewerViewModel,
    _config: &ViewerConfig,
    _exit_confirmation_armed: bool,
    _recorded_dims: (u16, u16),
    theme: &Theme,
) {
    // Create hit test registry for session viewer mouse interactions
    let mut hit_registry = HitTestRegistry::<SessionViewerMouseAction>::new();

    render_session_viewer(frame, view_model, &mut hit_registry, theme);
}

/// The standalone viewer's usage segments and their popups
/// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3, SVSB-AREQ6,
/// SVSB-AREQ10, § Context breakdown, § Cost popup, § Popups), for the `.ahr`
/// replay viewer (`ah agent replay --viewer`).
///
/// It owns the view's usage source (the recording's records, counted by
/// [`SessionUsage`], the one place a viewer counts them) and the status row's
/// hit zones of the last frame, as the row registered them
/// (`render_session_viewer`), so a click on `N% ctx`, the cost or the
/// spending rate lands on exactly the cells they are drawn in. The popups
/// are the shared status-row popup the switchable views draw too
/// ([`crate::view::status_popup`], SVSB-AREQ11), with the same content from
/// the same view models: while one is open it takes every key, and `Esc` or
/// a click outside closes it.
#[derive(Debug)]
pub struct ViewerContextBreakdown {
    usage: crate::view_model::context_breakdown::SessionUsage,
    hits: HitTestRegistry<SessionViewerMouseAction>,
    /// The one open status-row popup (SVSB-AREQ11).
    popup: Option<crate::view::status_popup::StatusPopup>,
    /// Where the cost popup's checkbox persists its choice
    /// (`tui.status-bar.cost`); `None` keeps it for this viewer only.
    cost_config_path: Option<std::path::PathBuf>,
    /// `tui.status-bar.gutter`: the row's gutter measured from the recorded
    /// agent's screen, or set (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ5).
    gutter: crate::view::status_bar::GutterSetting,
    /// `tui.status-bar.template` and the native views' templates
    /// (SVSB-AREQ8, SVSB-AREQ15).
    layout: crate::view::status_bar::StatusBarLayout,
    /// The status row widgets Extensions contribute, whose panels open as
    /// status-row popups (SVSB-AREQ9).
    widgets: crate::status_widgets::StatusWidgetHost,
    /// The template the last frame laid the row out from, which a click on
    /// a contributed widget resolves its index against.
    last_template: Option<crate::view::status_bar::StatusTemplate>,
    /// The id of the recorded session, which each contributed widget's
    /// plugin is told with the view; `None`: no plugin is told anything.
    viewed_session: Option<String>,
    /// The version popup's sources and its requests (SVSB-AREQ12, § Version
    /// popup, "In a replay"): the local version the `ah` binary handed the
    /// viewer, the hubs asked when the popup opens, and the recording's
    /// agent.
    versions: crate::view_model::version_popup::VersionPopupModel,
    /// The halts popup's `Open analytics` ran (SVSB-AREQ19) and the view
    /// model it belongs to has not been told yet: the host that owns the
    /// view model takes it ([`Self::take_analytics_request`]) and opens its
    /// Session Analytics view.
    analytics_requested: bool,
}

/// The one-row status bar of a standalone viewer whose session uses the
/// settings of `settings`: the shown figure and the rate window, applied to
/// `usage`.
fn apply_cost_settings(
    usage: &mut crate::view_model::context_breakdown::SessionUsage,
    settings: &Settings,
) {
    usage.set_cost_choice(settings.status_bar_cost());
    usage.set_cost_rate_window(settings.status_bar_cost_rate_window_minutes());
}

impl Default for ViewerContextBreakdown {
    /// No usage source: no `N% ctx`, no cost, no popup.
    fn default() -> Self {
        Self::new(Default::default())
    }
}

impl ViewerContextBreakdown {
    /// The segments of the view whose usage source is `usage`, with the
    /// default cost settings.
    pub fn new(usage: crate::view_model::context_breakdown::SessionUsage) -> Self {
        Self::with_settings(usage, &Settings::default())
    }

    /// [`Self::new`] showing the figure and rate window `settings` configure;
    /// the cost popup's checkbox writes to their configuration file.
    pub fn with_settings(
        mut usage: crate::view_model::context_breakdown::SessionUsage,
        settings: &Settings,
    ) -> Self {
        // A recording has no live session behind it: the breakdown says so and
        // the viewer asks nothing (SVSB-AREQ3, § Context breakdown).
        usage.mark_session_ended();
        apply_cost_settings(&mut usage, settings);
        Self {
            usage,
            hits: HitTestRegistry::new(),
            popup: None,
            cost_config_path: settings.status_bar_config_path.clone(),
            gutter: settings.status_bar_gutter(),
            layout: settings.status_bar_layout.clone(),
            widgets: crate::status_widgets::StatusWidgetHost::from_env(),
            last_template: None,
            viewed_session: None,
            versions: Default::default(),
            analytics_requested: false,
        }
    }

    /// The view's usage source.
    pub fn usage(&self) -> &crate::view_model::context_breakdown::SessionUsage {
        &self.usage
    }

    /// See [`Self::usage`] (a pinned clock in tests).
    pub fn usage_mut(&mut self) -> &mut crate::view_model::context_breakdown::SessionUsage {
        &mut self.usage
    }

    /// Show the usage source's `N% ctx` and cost segments in `view_model`'s
    /// status row (none when no source is attached), in the configured
    /// gutter.
    pub fn apply_to(&self, view_model: &mut SessionViewerViewModel) {
        view_model.set_footer_context_percent(self.usage.context_percent());
        view_model.set_footer_cost(self.usage.cost_segment());
        view_model.footer_model = self.usage.current_model();
        view_model.set_status_row_gutter_setting(self.gutter);
        view_model.set_status_bar_layout(self.layout.clone());
    }

    /// The contributed status row widgets and their popup (SVSB-AREQ9).
    pub fn status_widgets(&self) -> &crate::status_widgets::StatusWidgetHost {
        &self.widgets
    }

    /// Replace the contributed widgets' host (a test's own feed).
    pub fn set_status_widgets(&mut self, widgets: crate::status_widgets::StatusWidgetHost) {
        self.widgets = widgets;
    }

    /// Name the session the viewer shows (`None`: none), which each
    /// contributed widget's plugin is told with the view
    /// (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets).
    pub fn set_viewed_session(&mut self, session: Option<String>) {
        self.viewed_session = session.filter(|s| !s.is_empty());
    }

    /// See [`Self::set_viewed_session`].
    pub fn viewed_session(&self) -> Option<&str> {
        self.viewed_session.as_deref()
    }

    /// The open status-row popup, if any (SVSB-AREQ11).
    pub fn status_popup(&self) -> Option<&crate::view::status_popup::StatusPopup> {
        self.popup.as_ref()
    }

    fn popup_is(&self, kind: &crate::view::status_popup::StatusPopupKind) -> bool {
        self.popup.as_ref().is_some_and(|popup| popup.kind() == kind)
    }

    /// Whether the context breakdown popup is open.
    pub fn popup_open(&self) -> bool {
        self.popup_is(&crate::view::status_popup::StatusPopupKind::ContextBreakdown)
    }

    /// Whether the cost popup is open.
    pub fn cost_popup_open(&self) -> bool {
        self.popup_is(&crate::view::status_popup::StatusPopupKind::Cost)
    }

    /// Whether the version popup is open.
    pub fn version_popup_open(&self) -> bool {
        self.popup_is(&crate::view::status_popup::StatusPopupKind::Version)
    }

    /// Whether the halts popup is open (SVSB-AREQ19).
    pub fn halts_popup_open(&self) -> bool {
        self.popup_is(&crate::view::status_popup::StatusPopupKind::Halts)
    }

    /// Whether the halts popup's `Open analytics` ran since the last call:
    /// the host then opens its Session Analytics view.
    pub fn take_analytics_request(&mut self) -> bool {
        std::mem::take(&mut self.analytics_requested)
    }

    /// Open the context breakdown popup: a click on `N% ctx`, or the leader
    /// followed by `c` (LRK-AREQ9).
    pub fn open_context_popup(&mut self) {
        self.close_popup();
        self.popup = Some(crate::view::context_breakdown::context_popup());
    }

    /// Open the cost popup anchored to the cost segment: the leader followed
    /// by `$` (LRK-AREQ9).
    pub fn open_cost_popup(&mut self) {
        self.close_popup();
        self.popup = Some(crate::view::cost_popup::cost_popup_at(0));
    }

    /// Open the version popup (SVSB-AREQ12): a click on the leader-mode row's
    /// version item, or the leader followed by `v` (LRK-AREQ9). Opening asks
    /// the daemon for its hubs and each hub for its version.
    pub fn open_version_popup(&mut self) {
        self.close_popup();
        self.popup = Some(crate::view::version_popup::version_popup());
        self.versions.open();
    }

    /// The version popup's sources and the state of its requests.
    pub fn version_popup(&self) -> &crate::view_model::version_popup::VersionPopupModel {
        &self.versions
    }

    /// Set what the version popup and the version item show besides the
    /// hubs: the local version the `ah` binary hands over, the daemon whose
    /// hubs are listed, and the recording's agent.
    pub fn set_version_sources(
        &mut self,
        sources: crate::view_model::version_popup::VersionSources,
    ) {
        self.versions.set_sources(sources);
    }

    /// Whether a hub or the daemon answered the version popup since the last
    /// check: the replay loop redraws the popup.
    pub fn version_popup_changed(&self) -> bool {
        self.versions.changed()
    }

    /// Close the open popup; the version popup's requests still awaited are
    /// not asked for any more.
    fn close_popup(&mut self) {
        self.popup = None;
        self.versions.close();
    }

    /// The status row action whose hit zone the last frame drew at
    /// (`column`, `row`), if any.
    pub fn hit_at(&self, column: u16, row: u16) -> Option<SessionViewerMouseAction> {
        self.hits.hit_test(column, row).map(|hit| hit.action.clone())
    }

    /// Draw `view_model`'s frame, keeping its status row's hit zones, then
    /// the open popup above its segment. The segments are refreshed first:
    /// the spending rate moves with the clock.
    pub fn render(
        &mut self,
        frame: &mut Frame,
        view_model: &mut SessionViewerViewModel,
        theme: &Theme,
    ) {
        self.apply_to(view_model);
        let now = std::time::Instant::now();
        let open_panel = match self.popup.as_ref().map(|popup| popup.kind()) {
            Some(crate::view::status_popup::StatusPopupKind::Panel {
                contribution_id, ..
            }) => Some(contribution_id.as_str()),
            _ => None,
        };
        self.widgets.pump(now, open_panel);
        view_model.set_contributed_widgets(self.widgets.widgets().clone());
        // A widget's refused intent is said in the relay notice's place
        // (INT-AREQ7).
        for notice in self.widgets.take_notices() {
            view_model.status_template().announce_widget(notice, now);
        }
        self.last_template = Some(
            view_model
                .status_template()
                .resolve(
                    view_model.status_view(),
                    view_model.contributed_widgets(),
                    now,
                )
                .0,
        );
        // Tell each shown widget's plugin the recording's session and the
        // view (protocol 1.4, `specs/Plugin-Framework.md` § Per-viewer slot
        // content).
        if let Some(template) = &self.last_template {
            self.widgets.sync_viewer(
                self.viewed_session.as_deref(),
                view_model.status_view(),
                template,
                frame.area().width,
            );
        }
        self.hits.clear();
        render_session_viewer(frame, view_model, &mut self.hits, theme);
        if let Some(popup) = self.popup.as_mut() {
            let anchor = crate::view::status_popup::find_anchor(self.hits.zones(), popup);
            crate::view::status_popup::render_status_popup(
                frame,
                popup,
                anchor,
                &self.usage,
                &mut self.widgets,
                crate::view::status_popup::PopupModels {
                    versions: Some(&self.versions),
                    halts_leaves: &view_model.halts_leaves,
                },
                theme,
            );
        }
    }

    /// The cost popup's **Show real cost** checkbox: switch the shown figure
    /// and persist it when the settings came from configuration.
    pub fn toggle_real_cost(&mut self) {
        let choice = self.usage.cost_view().choice.other();
        self.usage.set_cost_choice(choice);
        if let Some(path) = &self.cost_config_path {
            if let Err(error) = crate::settings::persist_status_bar_cost(path, choice) {
                tracing::warn!(%error, path = %path.display(), "could not persist tui.status-bar.cost");
            }
        }
    }

    /// Run what a status-row popup's content key or click target does. The
    /// replay viewer's breakdown is of a recording, which the endpoint no
    /// longer holds, so asking again changes nothing (§ Context breakdown).
    fn run_popup_action(&mut self, action: crate::view::status_popup::PopupAction) {
        use crate::view::status_popup::PopupAction;
        match action {
            PopupAction::ToggleRealCost => self.toggle_real_cost(),
            PopupAction::RefreshContextBreakdown => {}
            // The replay viewer has no hub, so no account popup to open (nor
            // one to replace the cost popup with), and has no inbox to list.
            PopupAction::SwitchAccount
            | PopupAction::OpenInboxItem(_)
            | PopupAction::OpenAccountPopup
            | PopupAction::ConfirmLink
            | PopupAction::CancelLink => {}
            // The halts popup's `Open analytics`: it closes, and the host
            // opens its Session Analytics view.
            PopupAction::OpenAnalytics => {
                self.close_popup();
                self.analytics_requested = true;
            }
        }
    }

    /// A left click at (`column`, `row`): on `N% ctx` it opens the
    /// breakdown, on the cost or the spending rate the cost popup, on the
    /// halts indicator the halts popup (SVSB-AREQ19), on the
    /// leader-mode row's version item the version popup (SVSB-AREQ12), on a
    /// contributed widget its action (SVSB-AREQ9); while a popup is open
    /// (SVSB-AREQ11), a click outside it closes it and does nothing else, and
    /// one inside runs its content's target there (the cost popup's
    /// checkbox) or does nothing. Returns whether the click was taken.
    pub fn handle_click(&mut self, column: u16, row: u16) -> bool {
        use crate::view::status_popup::{PopupClickOutcome, StatusPopupKind};
        if let Some(popup) = self.popup.as_mut() {
            match popup.handle_click(column, row) {
                PopupClickOutcome::Close => self.close_popup(),
                PopupClickOutcome::Action(action) => self.run_popup_action(action),
                PopupClickOutcome::Taken => {}
            }
            return true;
        }
        let Some(hit) = self.hits.hit_test(column, row) else {
            return false;
        };
        match hit.action {
            SessionViewerMouseAction::ContributedWidget(index) => {
                let outcome = self
                    .last_template
                    .as_ref()
                    .map(|template| self.widgets.activate(template, index));
                if let Some(crate::status_widgets::WidgetActionOutcome::PanelOpened(id)) = outcome {
                    self.popup = Some(crate::status_widgets::StatusWidgetHost::panel_popup(
                        id, index,
                    ));
                }
                true
            }
            SessionViewerMouseAction::OpenContextBreakdown => {
                self.popup = Some(crate::view::context_breakdown::context_popup());
                true
            }
            SessionViewerMouseAction::OpenCostPopup => {
                let at = crate::view::status_popup::anchor_index_of(
                    self.hits.zones(),
                    &StatusPopupKind::Cost,
                    hit.rect,
                );
                self.popup = Some(crate::view::cost_popup::cost_popup_at(at));
                true
            }
            SessionViewerMouseAction::OpenVersionPopup => {
                self.open_version_popup();
                true
            }
            SessionViewerMouseAction::OpenHaltsPopup => {
                self.close_popup();
                self.popup = Some(crate::view::halts_popup::halts_popup());
                true
            }
            _ => false,
        }
    }

    /// A key: while a popup is open it takes every key (SVSB-AREQ11), the
    /// leader included: `Esc` closes it, the scroll keys scroll it, its
    /// content's keys act (`Space` or `Enter` toggles the cost popup's
    /// checkbox); otherwise no key is taken. The popups open from the row's
    /// segments and from the replay viewer's leader followers
    /// ([`ReplayViewer`], LRK-AREQ9); `F2` is the Agent Activity view's
    /// context sidebar, not a key of this viewer
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3). Returns whether the
    /// key was taken.
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        use crate::view::status_popup::PopupKeyOutcome;
        let Some(popup) = self.popup.as_mut() else {
            return false;
        };
        match popup.handle_key(key) {
            PopupKeyOutcome::Close => self.close_popup(),
            PopupKeyOutcome::Action(action) => self.run_popup_action(action),
            PopupKeyOutcome::Taken => {}
        }
        true
    }

    /// Whether a status-row popup is open: it takes every mouse event, and
    /// the wheel scrolls nothing under it.
    pub fn any_popup_open(&self) -> bool {
        self.popup.is_some()
    }
}

// TODO(M6): Replace `ah agent start --agent <type>` with the direct launcher
// command `ah <type>` once the unified E2E test passes with the new flow.
// See: milestones/CLI-Direct-Launchers.milestones.org M6
pub(crate) async fn launch_task_from_instruction(
    recording_terminal_state: Rc<RefCell<TerminalState>>,
    task_manager: Arc<dyn TaskManager>,
    session_launcher: Option<Arc<crate::view_model::dashboard_model::DashboardSessionLauncher>>,
    instruction: String,
    selected_agents: &[ah_domain_types::AgentChoice],
) {
    let current_snapshot = {
        let recording_state = recording_terminal_state.borrow();
        recording_state.all_snapshots().last().cloned()
    };

    if let Some(snapshot) = current_snapshot {
        tracing::info!(
            "Creating task from instruction at snapshot {} (byte offset: {}): {}",
            snapshot.anchor_byte,
            snapshot.anchor_byte,
            instruction
        );

        let task_id = uuid::Uuid::new_v4().to_string();
        let params = match ah_core::TaskLaunchParams::builder()
            .origin_front_end(ah_domain_types::OriginFrontEnd::Tui)
            .starting_point(ah_core::task_manager::StartingPoint::FilesystemSnapshot {
                snapshot_id: snapshot.anchor_byte.to_string(),
            })
            .working_copy_mode(ah_core::WorkingCopyMode::Isolated)
            .description(instruction)
            .agents(selected_agents.to_vec())
            .agent_type(AgentSoftware::Codex) // Default agent type
            .task_id(task_id)
            .build()
        {
            Ok(params) => params,
            Err(e) => {
                tracing::error!("Failed to create task launch params: {}", e);
                return;
            }
        };

        // M13c Pass D: route through the multiplexer-backed
        // `SessionLauncher` when configured. The viewer's instruction
        // overlay is a recorder feature; without a launcher the legacy
        // `task_manager.launch_task(...)` path produces the
        // "launch_task moved" failure introduced in Pass B.
        let launch_result = if let Some(launcher) = session_launcher.as_ref() {
            launcher.launch_via_task_manager(&*task_manager, params).await
        } else {
            task_manager.launch_task(params).await
        };

        match launch_result {
            ah_core::TaskLaunchResult::Success { session_ids, .. } => {
                if session_ids.len() == 1 {
                    tracing::info!(
                        "Successfully launched session {} from instruction",
                        session_ids[0]
                    );
                } else {
                    tracing::info!(
                        "Successfully launched {} sessions from instruction: {}",
                        session_ids.len(),
                        session_ids.join(", ")
                    );
                }
            }
            ah_core::TaskLaunchResult::Failure { error } => {
                tracing::error!("Failed to launch task from instruction: {}", error);
            }
        }
    } else {
        tracing::warn!("No snapshots available, cannot create task from instruction");
    }
}

/// What a key did in the `.ahr` replay viewer ([`ReplayViewer::handle_key`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ReplayKeyOutcome {
    /// Agent Harbor's leader layer took the key and the view's own keys never
    /// saw it: an open status-row popup, the leader, the key after the leader
    /// (a follower, `Esc` or a discarded key), or a key release.
    Taken,
    /// The view's own key routing handled it: a bare key, the instruction
    /// overlay or a search (a key none of them uses does nothing).
    View,
    /// `Enter` in the instruction overlay: launch a task from the
    /// instruction at the current snapshot with the agents it selected. The
    /// loop runs the launch ([`launch_task_from_instruction`]).
    Launch {
        instruction: String,
        agents: Vec<ah_domain_types::AgentChoice>,
    },
    /// The viewer quits: `q`, or the second `Esc`.
    Quit,
}

/// The `.ahr` replay viewer (`ah agent replay --viewer`): its view model, its
/// status row's popups and its leader (`specs/ah-agent-record.md` §6.0.5
/// LRK-AREQ9), with every key and mouse event routed here, apart from any
/// terminal, so the routing a test drives on ratatui's `TestBackend` is the
/// one [`ViewerEventLoop`] runs.
///
/// Key routing, in order:
///
/// 1. a key release does nothing (only presses and auto-repeats act);
/// 2. an open status-row popup takes every key, the leader included
///    (SVSB-AREQ11);
/// 3. an auto-repeat of a held leader does nothing, and leaves leader mode
///    as it was (LRK-AREQ2);
/// 4. in leader mode the key is a follower: `c`, `$` and `v`
///    ([`crate::live_keys::REPLAY_FOLLOWERS`], with or without Shift) open
///    the context breakdown, the cost popup and the version popup; `Esc`
///    leaves leader mode without arming the exit confirmation; any other key
///    is discarded (leader `q` does not quit);
/// 5. outside the instruction overlay and a search, which take the leader
///    like any other key, a press of `keys:ah-leader` (every spelling the
///    user's keymap matches) enters leader mode;
/// 6. everything else is the viewer's own bare keys, exactly as before the
///    leader: `q`, `i`, `/`, the scroll keys, `[`/`]`, the snapshot keys and
///    `Esc` (twice to quit).
pub struct ReplayViewer {
    view_model: SessionViewerViewModel,
    /// The status row's segments and the one open popup.
    context: ViewerContextBreakdown,
    /// The user's settings: the keymap the leader, its followers and the
    /// snapshot keys resolve against (`[tui.keymap]`), and the status row's.
    settings: Settings,
    /// How the caption names the leader in this host (LRK-AREQ2).
    leader_form: crate::live_keys::LeaderForm,
    /// Leader mode: the next key press is a follower (LRK-AREQ9).
    leader_pending: bool,
    /// The port the status row's `tools` chips open the workspace tools
    /// through, and which says which tools have a chip
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ13): the replay
    /// viewer's leader opens only its popups (LRK-AREQ9), so the chips are
    /// its only way to a tool. Every tool is unconfigured, and no chip shown,
    /// until one is set ([`Self::set_workspace_tools`]).
    workspace_tools: Box<dyn crate::workspace_tools::WorkspaceTools>,
    /// The recording's analytics, folded from its session events
    /// ([`Self::set_session_events`]): what the halts popup's `Open
    /// analytics` draws (`specs/Session-Viewer-Status-Bar.md` § "Open
    /// analytics in the recorder and the viewers").
    analytics_fold: ah_analytics::SessionAnalyticsFold,
    /// The open Session Analytics view, drawn over the whole terminal. While
    /// it is open it takes every key and every mouse event; `Esc` closes it.
    analytics: Option<crate::view_model::AnalyticsViewModel>,
    theme: Theme,
}

impl ReplayViewer {
    /// A replay viewer over `view_model` with the default settings and no
    /// usage source; [`Self::set_session_usage_with_settings`] attaches the
    /// recording's.
    pub fn new(view_model: SessionViewerViewModel, theme: Theme) -> Self {
        Self {
            view_model,
            context: ViewerContextBreakdown::default(),
            settings: Settings::default(),
            leader_form: crate::live_keys::LeaderForm::default(),
            leader_pending: false,
            workspace_tools: Box::new(crate::workspace_tools::UnconfiguredWorkspaceTools),
            analytics_fold: ah_analytics::SessionAnalyticsFold::new(
                crate::switchable::HOSTED_SESSION_SCOPE,
            ),
            analytics: None,
            theme,
        }
    }

    /// Give the recording's session events, in order, to its analytics,
    /// replacing what was folded before.
    pub fn set_session_events(&mut self, events: &[ah_rest_api_contract::SessionEvent]) {
        let mut fold = ah_analytics::SessionAnalyticsFold::new(crate::switchable::hosted_fold_id(
            crate::replay::contract_session_id(events).as_deref(),
            self.context.viewed_session(),
        ));
        for event in events {
            fold.observe(event);
        }
        self.analytics_fold = fold;
    }

    /// Whether the Session Analytics view is open.
    pub fn analytics_open(&self) -> bool {
        self.analytics.is_some()
    }

    /// Open the Session Analytics view over the whole terminal (SVSB-AREQ19),
    /// with the snapshot count and size the changes segment shows.
    fn open_session_analytics(&mut self) {
        let indicators = self.view_model.status_bar_indicators();
        let footprint = ah_analytics::SnapshotFootprintInput {
            snapshot_count: indicators.changes_recorded as u64,
            total_nominal_bytes: indicators.disk_bytes,
            total_reclaimable_bytes: 0,
        };
        self.leader_pending = false;
        self.analytics = Some(crate::view_model::AnalyticsViewModel::for_session(
            &self.analytics_fold,
            footprint,
        ));
    }

    /// Open the workspace tools of the recorded session through `tools`:
    /// the status row shows a keyless chip per tool it says is configured
    /// (`Shell  Changes  Editor`), and a click on one opens that tool, or
    /// focuses the one already open (SVSB-AREQ13, TWT-AREQ2).
    pub fn set_workspace_tools(&mut self, tools: Box<dyn crate::workspace_tools::WorkspaceTools>) {
        self.workspace_tools = tools;
    }

    /// Attach the view's usage source (the recording's usage records) with
    /// the cost figure, rate window, gutter, templates and keymap `settings`
    /// configure. The version popup's sources are kept.
    pub fn set_session_usage_with_settings(
        &mut self,
        usage: crate::view_model::context_breakdown::SessionUsage,
        settings: &Settings,
    ) {
        let sources = self.context.version_popup().sources().clone();
        let viewed_session = self.context.viewed_session().map(str::to_string);
        self.context = ViewerContextBreakdown::with_settings(usage, settings);
        self.context.set_version_sources(sources);
        self.context.set_viewed_session(viewed_session);
        self.context.apply_to(&mut self.view_model);
        self.settings = settings.clone();
    }

    /// Set the version popup's sources (SVSB-AREQ12, "In a replay").
    pub fn set_version_sources(
        &mut self,
        sources: crate::view_model::version_popup::VersionSources,
    ) {
        self.context.set_version_sources(sources);
    }

    /// Name the recorded session, which each contributed status row
    /// widget's plugin is told with the view (protocol 1.4).
    pub fn set_viewed_session(&mut self, session: Option<String>) {
        self.context.set_viewed_session(session);
    }

    /// Name the leader as `form` in the status row's caption (LRK-AREQ2):
    /// the replay command passes [`crate::live_keys::LeaderForm::detect`].
    pub fn set_leader_form(&mut self, form: crate::live_keys::LeaderForm) {
        self.leader_form = form;
    }

    /// The view model.
    pub fn view_model(&self) -> &SessionViewerViewModel {
        &self.view_model
    }

    /// See [`Self::view_model`].
    pub fn view_model_mut(&mut self) -> &mut SessionViewerViewModel {
        &mut self.view_model
    }

    /// The status row's segments and popups.
    pub fn context(&self) -> &ViewerContextBreakdown {
        &self.context
    }

    /// See [`Self::context`] (a pinned clock, a test's widget feed).
    pub fn context_mut(&mut self) -> &mut ViewerContextBreakdown {
        &mut self.context
    }

    /// The open status-row popup, if any.
    pub fn status_popup(&self) -> Option<&crate::view::status_popup::StatusPopup> {
        self.context.status_popup()
    }

    /// Whether leader mode is active: the next key press is a follower.
    pub fn leader_pending(&self) -> bool {
        self.leader_pending
    }

    /// Draw the frame: the status row with the leader caption, or the
    /// leader-mode row while leader mode is active, then the open popup.
    pub fn render(&mut self, frame: &mut Frame) {
        // The Session Analytics view covers the whole terminal.
        if let Some(analytics) = self.analytics.as_mut() {
            let area = frame.area();
            crate::view::analytics_view::render_analytics_screen(
                frame,
                analytics,
                area,
                &self.theme,
            );
            self.theme.finish_frame(frame.buffer_mut());
            return;
        }
        let keymap = self.settings.keymap();
        self.view_model.status_shortcuts = crate::view::status_bar::StatusShortcuts {
            tools: crate::live_keys::keyless_tool_chips(&self.workspace_tools.configured()),
            ..crate::live_keys::replay_status_shortcuts(&keymap, self.leader_form)
        };
        self.view_model.replay_leader =
            Some(crate::view_model::session_viewer_model::ReplayLeaderRow {
                leader_followers: self
                    .leader_pending
                    .then(|| crate::live_keys::replay_leader_followers(&keymap)),
                version_item: self
                    .leader_pending
                    .then(|| self.context.version_popup().item_version()),
            });
        self.context.render(frame, &mut self.view_model, &self.theme);
        // A `terminal` theme's dim roles (TCT-AREQ2).
        self.theme.finish_frame(frame.buffer_mut());
    }

    /// Route one key event (see the type's documentation for the order).
    pub fn handle_key(&mut self, key: KeyEvent) -> ReplayKeyOutcome {
        use ratatui::crossterm::event::KeyEventKind;
        if key.kind == KeyEventKind::Release {
            return ReplayKeyOutcome::Taken;
        }
        // The Session Analytics view takes every key; `Esc` closes it.
        if let Some(analytics) = self.analytics.as_mut() {
            if analytics.handle_overlay_key(key.code)
                == crate::view_model::AnalyticsOverlayKey::Close
            {
                self.analytics = None;
            }
            return ReplayKeyOutcome::Taken;
        }
        // The open popup takes every key (§ Popups).
        if self.context.handle_key(&key) {
            self.follow_analytics_request();
            return ReplayKeyOutcome::Taken;
        }
        let keymap = self.settings.keymap();
        let overlay = self.view_model.task_entry_visible || self.view_model.search_state.is_some();
        let is_leader = !overlay && keymap.matches(KeyboardOperation::AhLeader, &key);
        if is_leader && key.kind == KeyEventKind::Repeat {
            return ReplayKeyOutcome::Taken;
        }
        if std::mem::take(&mut self.leader_pending) {
            self.run_follower(&key, &keymap);
            return ReplayKeyOutcome::Taken;
        }
        if is_leader {
            self.leader_pending = true;
            self.disarm_exit_confirmation();
            return ReplayKeyOutcome::Taken;
        }
        self.handle_view_key(key)
    }

    /// The halts popup's `Open analytics` (SVSB-AREQ19): open the Session
    /// Analytics view of the recording
    /// (`specs/Session-Viewer-Status-Bar.md` § "Open analytics in the recorder
    /// and the viewers").
    fn follow_analytics_request(&mut self) {
        if self.context.take_analytics_request() {
            self.open_session_analytics();
        }
    }

    /// The key after the leader (LRK-AREQ9).
    fn run_follower(&mut self, key: &KeyEvent, keymap: &crate::settings::KeymapConfig) {
        if key.code == KeyCode::Esc {
            return;
        }
        match crate::live_keys::replay_follower_for(keymap, key) {
            Some(KeyboardOperation::ShowContextBreakdown) => self.context.open_context_popup(),
            Some(KeyboardOperation::ShowCostBreakdown) => self.context.open_cost_popup(),
            Some(KeyboardOperation::ShowVersionPopup) => self.context.open_version_popup(),
            // Meant for Agent Harbor, so never run as the viewer's own key:
            // the leader again, the live recorder's other followers (`h`,
            // `?`, `a`, `Tab` the switch, `t`, `g` and `e` the workspace
            // tools, which a replay does not open from the keyboard) and
            // its commands are discarded (LRK-AREQ9).
            _ => {}
        }
    }

    /// Open `tool` from its chip as its key would in the live recorder
    /// ([`crate::workspace_tools::open_workspace_tool`], `OpenOrFocus`); a
    /// tool that is not configured, did not open, or opened with a pane that
    /// could not be marked is said in the status row's notice place for the
    /// template notice's time.
    ///
    /// The replay viewer composes no views of its own, so a tool the port
    /// asks it to host (no external multiplexer) is reported as not opened.
    fn open_workspace_tool(&mut self, tool: crate::workspace_tools::WorkspaceTool) {
        use crate::workspace_tools::{ToolOpened, WorkspaceToolError};
        let notice = match crate::workspace_tools::open_workspace_tool(
            self.workspace_tools.as_mut(),
            tool,
            crate::workspace_tools::ToolOpening::OpenOrFocus,
        ) {
            Ok(ToolOpened::Placed) => return,
            Ok(ToolOpened::PlacedUnmarked) => crate::workspace_tools::unmarked_tool_notice(tool),
            Ok(ToolOpened::InViewer(_)) => WorkspaceToolError::Failed {
                tool,
                message: "the replay viewer opens tools only in a terminal multiplexer".to_string(),
            }
            .to_string(),
            Err(error) => error.to_string(),
        };
        self.view_model
            .status_template()
            .announce_widget(notice, std::time::Instant::now());
    }

    fn disarm_exit_confirmation(&mut self) {
        self.view_model.exit_confirmation_armed = false;
        self.view_model.status_bar.exit_confirmation_message = None;
    }

    /// Handle ESC key dismissal logic (similar to dashboard's handle_dismiss_overlay)
    fn handle_dismiss_overlay(&mut self) -> bool {
        // First priority: dismiss instruction entry if it exists
        if self.view_model.task_entry_visible {
            self.view_model.cancel_instruction_overlay();
            // Don't return here - continue to check for exit confirmation
        }

        // Second priority: exit search mode if active
        if self.view_model.search_state.is_some() {
            self.view_model.exit_search();
            self.disarm_exit_confirmation();
            return false;
        }

        // Third priority: handle exit confirmation (return expression style)
        if self.view_model.exit_confirmation_armed {
            // Second ESC - quit
            true
        } else {
            // First ESC - arm confirmation
            self.view_model.exit_confirmation_armed = true;
            self.view_model.status_bar.exit_confirmation_message =
                Some("Press ESC again to quit".to_string());
            false
        }
    }

    /// The viewer's own keys, as they were before the leader.
    fn handle_view_key(&mut self, key: KeyEvent) -> ReplayKeyOutcome {
        // Clear exit confirmation on any non-ESC key
        if !matches!(key.code, KeyCode::Esc) {
            self.disarm_exit_confirmation();
        }

        // Handle ESC key with dismiss overlay logic
        if key.code == KeyCode::Esc {
            return if self.handle_dismiss_overlay() {
                ReplayKeyOutcome::Quit
            } else {
                ReplayKeyOutcome::View
            };
        }

        // Check if this is a MoveToPreviousSnapshot or MoveToNextSnapshot operation that should be handled
        // by the session viewer model even when task entry is visible
        if let Some(operation) = SESSION_VIEWER_MODE.resolve_key_to_operation(&key, &self.settings)
        {
            if matches!(
                operation,
                KeyboardOperation::MoveToPreviousSnapshot | KeyboardOperation::MoveToNextSnapshot
            ) {
                // These operations should be handled by the session viewer model
                // Convert to SessionViewerMsg and handle it
                let msgs = self.view_model.update(SessionViewerMsg::Key(key));
                // Process any returned messages (though these operations typically return empty vec)
                if msgs.contains(&super::Msg::Quit) {
                    return ReplayKeyOutcome::Quit;
                }
                return ReplayKeyOutcome::View;
            }
        }

        // First handle draft card input if it exists
        if self.view_model.task_entry_visible {
            let handled = self.view_model.handle_instruction_key(&key);
            if handled {
                return ReplayKeyOutcome::View;
            }

            if key.code == KeyCode::Enter {
                if let Some(instruction) = self.view_model.instruction_text() {
                    self.view_model.cancel_instruction_overlay();
                    let agents = self
                        .view_model
                        .task_entry_overlay()
                        .map(|entry| entry.selected_agents.clone())
                        .unwrap_or_default();
                    return ReplayKeyOutcome::Launch {
                        instruction,
                        agents,
                    };
                }
                return ReplayKeyOutcome::View;
            }

            // If the overlay is active, consume all other keys
            return ReplayKeyOutcome::View;
        }

        // Handle keys that are not for the draft card

        match key.code {
            KeyCode::Char('q') => {
                return ReplayKeyOutcome::Quit;
            }
            KeyCode::Char('i') if key.modifiers.is_empty() => {
                let row_id = self.view_model.scroll_offset.as_usize().to_string();
                self.view_model.start_instruction_overlay(&row_id, None);
            }
            KeyCode::Char('/') => {
                self.view_model.start_search();
            }
            KeyCode::Up => {
                self.view_model.scroll_up(1);
            }
            KeyCode::Down => {
                self.view_model.scroll_down(1, self.view_model.display_rows() as usize);
            }
            KeyCode::PageUp => {
                let viewport = self.view_model.display_rows() as usize;
                self.view_model.scroll_up(viewport);
            }
            KeyCode::PageDown => {
                let viewport = self.view_model.display_rows() as usize;
                self.view_model.scroll_down(viewport, viewport);
            }
            KeyCode::Char('[') => {
                self.view_model.prev_search_result();
            }
            KeyCode::Char(']') => {
                self.view_model.next_search_result();
            }
            _ => {}
        }

        ReplayKeyOutcome::View
    }

    /// Route one mouse event: the wheel scrolls the view, a left click on the
    /// leader caption enters leader mode (LRK-AREQ9), one on a `tools` chip
    /// opens its workspace tool (SVSB-AREQ13), one on a segment or the
    /// version item opens its popup (and ends leader mode). While a status-row
    /// popup is open only a left click does anything (SVSB-AREQ11, "Clicks"):
    /// the wheel scrolls nothing under it.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        // The Session Analytics view takes every mouse event and has no
        // click target.
        if self.analytics.is_some() {
            return;
        }
        let left_press = matches!(
            mouse.kind,
            event::MouseEventKind::Down(event::MouseButton::Left)
        );
        if self.context.any_popup_open() && !left_press {
            return;
        }
        match mouse.kind {
            event::MouseEventKind::Down(event::MouseButton::Left) => {
                if !self.context.any_popup_open()
                    && matches!(
                        self.context.hit_at(mouse.column, mouse.row),
                        Some(SessionViewerMouseAction::EnterLeader)
                    )
                {
                    self.leader_pending = true;
                    return;
                }
                // `? All shortcuts` opens the help modal, as `?` does
                // (SVSB-AREQ14).
                if !self.context.any_popup_open()
                    && matches!(
                        self.context.hit_at(mouse.column, mouse.row),
                        Some(SessionViewerMouseAction::ShowAllShortcuts)
                    )
                {
                    self.view_model.show_shortcut_help = true;
                    return;
                }
                // A `tools` chip opens its tool, or focuses the one already
                // open (SVSB-AREQ13); what goes wrong is said in the relay
                // notice's place, as the live recorder says it.
                if !self.context.any_popup_open() {
                    if let Some(SessionViewerMouseAction::OpenWorkspaceTool(tool)) =
                        self.context.hit_at(mouse.column, mouse.row)
                    {
                        self.open_workspace_tool(tool);
                        return;
                    }
                }
                self.context.handle_click(mouse.column, mouse.row);
                self.follow_analytics_request();
                if self.context.any_popup_open() {
                    self.leader_pending = false;
                }
            }
            event::MouseEventKind::ScrollUp | event::MouseEventKind::ScrollLeft => {
                // ScrollLeft included: Ghostty+tmux 3.6 encodes vertical wheel as
                // SGR buttons 6/7 (horizontal) instead of 4/5 (vertical).
                let _ = self.view_model.update(SessionViewerMsg::MouseScrollUp);
            }
            event::MouseEventKind::ScrollDown | event::MouseEventKind::ScrollRight => {
                let _ = self.view_model.update(SessionViewerMsg::MouseScrollDown);
            }
            _ => {}
        }
    }
}

// Restore terminal state when the event loop drops
impl Drop for ViewerEventLoop {
    fn drop(&mut self) {
        // Ignore errors during teardown
        let _ = self.terminal.show_cursor();
        terminal::cleanup_terminal();
    }
}

/// Event loop for the terminal viewer: a [`ReplayViewer`] on the real
/// terminal, and the task launch its instruction overlay asks for.
pub struct ViewerEventLoop {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
    viewer: ReplayViewer,
    config: ViewerConfig,
    task_manager: std::sync::Arc<dyn TaskManager>,
    /// Multiplexer-backed launcher for the instruction-overlay launch flow
    /// (M13c Pass D). When `None`, launch attempts surface a clear
    /// "launch_task moved" failure from the headless task manager.
    session_launcher:
        Option<std::sync::Arc<crate::view_model::dashboard_model::DashboardSessionLauncher>>,
}

impl ViewerEventLoop {
    /// Create a new event loop
    pub fn new(
        view_model: SessionViewerViewModel,
        config: ViewerConfig,
        task_manager: std::sync::Arc<dyn TaskManager>,
        theme: Theme,
    ) -> io::Result<Self> {
        let mut config_terminal = TerminalConfig::minimal();
        // Enable mouse capture so crossterm receives scroll/click events from the terminal.
        // Without this, mouse events are silently dropped by crossterm's event reader.
        config_terminal.mouse_capture = true;
        Self::new_with_config(view_model, config, task_manager, config_terminal, theme)
    }

    /// Create a new event loop with custom terminal config
    pub fn new_with_config(
        view_model: SessionViewerViewModel,
        config: ViewerConfig,
        task_manager: std::sync::Arc<dyn TaskManager>,
        terminal_config: TerminalConfig,
        theme: Theme,
    ) -> io::Result<Self> {
        // Enter alternate screen and enable raw mode before building Terminal
        if let Err(e) = terminal::setup_terminal(terminal_config) {
            return Err(io::Error::other(format!("{}", e)));
        }

        let backend = CrosstermBackend::new(std::io::stdout());
        let mut terminal = Terminal::new(backend)?;
        // Ensure a pristine first frame
        terminal.clear()?;

        Ok(Self {
            terminal,
            viewer: ReplayViewer::new(view_model, theme),
            config,
            task_manager,
            session_launcher: None,
        })
    }

    /// The viewer the loop drives.
    pub fn viewer_mut(&mut self) -> &mut ReplayViewer {
        &mut self.viewer
    }

    /// Attach the view's usage source (the recording's usage records): the
    /// status row shows its `N% ctx`, which opens the breakdown.
    pub fn set_session_usage(&mut self, usage: crate::view_model::context_breakdown::SessionUsage) {
        self.set_session_usage_with_settings(usage, &Settings::default());
    }

    /// [`Self::set_session_usage`] showing the cost figure and rate window
    /// `settings` configure (`tui.status-bar.cost`,
    /// `tui.status-bar.cost-rate-window`), with the status-row gutter they
    /// configure (`tui.status-bar.gutter`, see [`ViewerContextBreakdown`])
    /// and their keymap (`[tui.keymap]`, the leader's among them).
    pub fn set_session_usage_with_settings(
        &mut self,
        usage: crate::view_model::context_breakdown::SessionUsage,
        settings: &Settings,
    ) {
        self.viewer.set_session_usage_with_settings(usage, settings);
    }

    /// Configure the multiplexer-backed session launcher used by the
    /// instruction-overlay launch flow (M13c Pass D).
    pub fn set_session_launcher(
        &mut self,
        launcher: std::sync::Arc<crate::view_model::dashboard_model::DashboardSessionLauncher>,
    ) {
        self.session_launcher = Some(launcher);
    }

    /// Run the event loop until quit. Every pass draws a frame, at least one
    /// per poll interval, so each answer the version popup receives is drawn
    /// within 100 ms of arriving.
    pub async fn run(&mut self) -> io::Result<()> {
        loop {
            // Update viewer state
            update_row_metadata_with_autofollow(self.viewer.view_model_mut(), &self.config);

            // Draw the UI
            let viewer = &mut self.viewer;
            self.terminal.draw(|f| viewer.render(f))?;

            // Handle input with timeout
            if event::poll(Duration::from_millis(100))? {
                match event::read()? {
                    Event::Key(key) => {
                        // Debug logging for key events
                        debug!(
                            key_code = ?key.code,
                            modifiers = ?key.modifiers,
                            key_kind = ?key.kind,
                            focus_element = ?self.viewer.view_model().focus_element,
                            "Key event received in replay viewer"
                        );

                        match self.viewer.handle_key(key) {
                            ReplayKeyOutcome::Quit => break,
                            ReplayKeyOutcome::Launch {
                                instruction,
                                agents,
                            } => {
                                launch_task_from_instruction(
                                    self.viewer.view_model().recording_terminal_state.clone(),
                                    Arc::clone(&self.task_manager),
                                    self.session_launcher.clone(),
                                    instruction,
                                    &agents,
                                )
                                .await;
                            }
                            ReplayKeyOutcome::Taken | ReplayKeyOutcome::View => {}
                        }
                    }
                    Event::Mouse(mouse) => {
                        self.viewer.handle_mouse(mouse);
                    }
                    _ => {}
                }
            }
        }

        Ok(())
    }
}

/// What a session's account binding and rate-limit wait look like in the
/// viewer (`RAR6`): the account it is bound to, the account it switched away
/// from, and a live countdown while it waits out a 5-hour limit.
///
/// Built from the durable session events rather than from a snapshot, so a
/// viewer that joins mid-session reaches the same state by replaying them --
/// which is also what makes it testable without a server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionAccountIndicators {
    bound_account: Option<String>,
    switched_from: Option<String>,
    wait: Option<RateLimitWaitIndicator>,
}

/// A live 5-hour limit wait, held as the reset instant the event carried.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RateLimitWaitIndicator {
    account: String,
    reset_at_ms: u64,
}

impl SessionAccountIndicators {
    /// Fold one durable session event in.
    ///
    /// Unknown events are ignored rather than refused: the viewer must keep
    /// rendering a session whose log carries events it does not surface.
    pub fn apply(&mut self, event: &ah_rest_api_contract::SessionEvent) {
        use ah_rest_api_contract::SessionEvent;
        fn text(raw: &[u8]) -> String {
            String::from_utf8_lossy(raw).into_owned()
        }
        match event {
            SessionEvent::SessionStarted(started) => {
                self.bound_account = started.associated_account.as_deref().map(text);
            }
            SessionEvent::SessionWaitingForRateLimitReset(waiting) => {
                self.wait = Some(RateLimitWaitIndicator {
                    account: text(&waiting.account),
                    reset_at_ms: waiting.reset_at_ms,
                });
            }
            SessionEvent::SessionRateLimitWaitCompleted(_) => {
                // However it ended -- resumed on the same account or switched
                // away -- the session is no longer waiting, so the countdown
                // goes. A badge that outlived its wait would be a lie.
                self.wait = None;
            }
            SessionEvent::SessionAccountSwitched(switched) => {
                self.switched_from = switched.from_account.as_deref().map(text);
                self.bound_account = Some(text(&switched.to_account));
            }
            _ => {}
        }
    }

    /// The header line, as of `now_ms`.
    ///
    /// The countdown is derived from the reset instant every time it renders,
    /// never stored: a stored remainder would be wrong the moment the frame
    /// was not redrawn, which for a five-hour wait is most of the time.
    pub fn render(&self, now_ms: u64) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(account) = &self.bound_account {
            parts.push(format!("account {account}"));
        }
        if let Some(from) = &self.switched_from {
            parts.push(format!("switched from {from}"));
        }
        if let Some(wait) = &self.wait {
            let remaining = wait.reset_at_ms.saturating_sub(now_ms) / 1_000;
            parts.push(format!(
                "waiting on {} {}",
                wait.account,
                format_countdown(remaining)
            ));
        }
        parts.join(" · ")
    }
}

/// A countdown, rendered so hours read as hours.
///
/// The 5-hour limit means the remainder is routinely hours; `format_duration`
/// in `fleet_status` measures *elapsed* time and would render four hours as
/// `252m 0s`.
fn format_countdown(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {secs:02}s")
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod rar6_tests {
    use super::*;
    use ah_rest_api_contract::{
        SessionAccountSwitchedEvent, SessionEvent, SessionRateLimitWaitCompletedEvent,
        SessionStartedEvent, SessionWaitingForRateLimitResetEvent,
    };

    const NOW_MS: u64 = 1_700_000_000_000;

    fn started(account: &str) -> SessionEvent {
        SessionEvent::SessionStarted(SessionStartedEvent {
            associated_account: Some(account.as_bytes().to_vec()),
            associated_provider: Some(b"anthropic".to_vec()),
            llm_policy: None,
            timestamp: NOW_MS / 1_000,
        })
    }

    /// `wait_seconds` is set alongside `reset_at_ms` because the real event
    /// carries both -- and the indicator deliberately reads the instant, since
    /// `wait_seconds` is only the remainder at the moment of emission.
    fn waiting(account: &str, remaining_secs: u64) -> SessionEvent {
        SessionEvent::SessionWaitingForRateLimitReset(SessionWaitingForRateLimitResetEvent {
            account: account.as_bytes().to_vec(),
            provider: Some(b"anthropic".to_vec()),
            limit_window: Some(b"5h".to_vec()),
            reset_at_ms: NOW_MS + remaining_secs * 1_000,
            wait_seconds: remaining_secs,
            mode: b"wait".to_vec(),
            timestamp: NOW_MS / 1_000,
        })
    }

    fn switched(from: &str, to: &str) -> SessionEvent {
        SessionEvent::SessionAccountSwitched(SessionAccountSwitchedEvent {
            from_account: Some(from.as_bytes().to_vec()),
            to_account: to.as_bytes().to_vec(),
            provider: Some(b"anthropic".to_vec()),
            reason: b"rate-limit".to_vec(),
            timestamp: NOW_MS / 1_000,
        })
    }

    fn completed(account: &str) -> SessionEvent {
        SessionEvent::SessionRateLimitWaitCompleted(SessionRateLimitWaitCompletedEvent {
            account: account.as_bytes().to_vec(),
            outcome: b"resumed_same_account".to_vec(),
            timestamp: NOW_MS / 1_000,
        })
    }

    /// `RAR6`: a session that waits out a 5-hour limit and then switches
    /// account shows its bound account, the countdown, and where it came from.
    #[test]
    fn test_rest_and_tui_surface_associated_account_and_rate_limit_wait_countdown() {
        let mut indicators = SessionAccountIndicators::default();
        indicators.apply(&started("company-a-primary"));
        let bound = indicators.render(NOW_MS);
        assert!(
            bound.contains("company-a-primary"),
            "the bound account is shown: {bound}"
        );

        indicators.apply(&waiting("company-a-primary", 480));
        let frame = indicators.render(NOW_MS);
        assert!(
            frame.contains("company-a-primary"),
            "the account stays visible while waiting: {frame}"
        );
        assert!(
            frame.contains("8m 00s"),
            "the countdown reads as the 480 s that remain, not as a raw instant: {frame}"
        );

        indicators.apply(&switched("company-a-primary", "company-a-backup"));
        let switched_frame = indicators.render(NOW_MS);
        assert!(
            switched_frame.contains("company-a-backup"),
            "the newly bound account is shown: {switched_frame}"
        );
        assert!(
            switched_frame.contains("company-a-primary"),
            "and where it switched from, as an audit trail: {switched_frame}"
        );
    }

    /// The negative control: the countdown is cleared when the wait ends, so a
    /// badge cannot outlive the wait it describes.
    #[test]
    fn a_completed_wait_clears_the_countdown() {
        let mut indicators = SessionAccountIndicators::default();
        indicators.apply(&started("company-a-primary"));
        indicators.apply(&waiting("company-a-primary", 480));
        assert!(
            indicators.render(NOW_MS).contains("8m 00s"),
            "waiting first"
        );

        indicators.apply(&completed("company-a-primary"));
        let cleared = indicators.render(NOW_MS);
        assert!(
            !cleared.contains("waiting on"),
            "the waiting badge is gone: {cleared}"
        );
        assert!(
            cleared.contains("company-a-primary"),
            "the bound account remains: {cleared}"
        );
    }

    /// The countdown derives from the reset instant on every render, so a
    /// frame drawn later shows less time without any event arriving.
    #[test]
    fn the_countdown_follows_the_clock_not_a_stored_remainder() {
        let mut indicators = SessionAccountIndicators::default();
        indicators.apply(&waiting("company-a-primary", 4 * 3600 + 12 * 60));
        assert!(
            indicators.render(NOW_MS).contains("4h 12m"),
            "hours read as hours"
        );
        assert!(
            indicators.render(NOW_MS + 3600 * 1_000).contains("3h 12m"),
            "an hour later, without a new event"
        );
    }
}
