// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ViewModel for the Agent Activity TUI mock mode.
//!
//! The goal of milestone 0.5 is to allow the session viewer to be driven by
//! mock-agent transcripts without requiring a live VT stream. This lightweight
//! ViewModel focuses on scrollable presentation of agent activity rows
//! (thoughts, tool calls, file edits, etc.) that come from scenario playback.

use crate::clock::{Clock, SystemClock};
use crate::settings::{KeyboardOperation, Settings};
use crate::view_model::TaskEntryViewModel;
use crate::view_model::input::{InputState, minor_modes};

use crate::view_model::task_execution::{AgentActivityRow, process_activity_event_with_clock};
use ah_core::SessionEvent;
use std::sync::Arc;

/// Default bound on the Agent Activity timeline's retain-tail
/// (Session-Viewer-UI-Extensions M1).
///
/// The full-screen Agent Activity UI keeps a scrollable history, so — unlike the
/// dashboard's per-session mini activity preview (`Settings::activity_rows`,
/// default 3) — it must retain far more than a handful of rows. Both the live
/// ingestion via [`AgentSessionViewModel::handle_session_event`] and the M1
/// catch-up hydration path bound the timeline to this many most-recent rows,
/// evicting the oldest first so long sessions stay memory-bounded while the
/// visible catch-up window is complete.
pub const AGENT_ACTIVITY_RETAIN_MAX: usize = 2000;

/// Information about a single file in the agent's context.
#[derive(Debug, Clone)]
pub struct ContextFileInfo {
    pub path: String,
    pub reason: String, // "requested", "agents_md", "referenced_guide"
}

/// Messages emitted by the Agent Activity view model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSessionMsg {
    QuitRequested,
    RedrawRequested,
    ActivateControl {
        index: usize,
        action: ControlAction,
    },
    ForkAt(usize),
    TaskEntry(KeyboardOperation),
    /// Runtime request to switch away from the Agent Activity UI back to the
    /// native SessionViewer TUI (Session-Viewer-UI-Extensions M2). The
    /// switchable session loop flips the active view without tearing down the
    /// session; this model keeps ingesting activity rows while hidden.
    ToggleAgentActivityUi,
    /// A sudo-broker approval decision was made in the approval dialog. The
    /// agent-session loop posts `(id, outcome)` to the broker's
    /// `PendingRegistry::resolve`, unblocking the escalated invocation.
    SudoDecision {
        /// The escalated request's id.
        id: u64,
        /// The decision plus optional transient credential.
        outcome: ah_sudo_broker::ApprovalOutcome,
    },
    /// An egress-broker domain-approval decision was made in the approval dialog
    /// (EG1). The agent-session loop posts `(id, outcome)` to the broker's
    /// `PendingRegistry<DomainApprovalRequest>::resolve`, unblocking the parked
    /// `ah agent request-domain` call. A domain grant carries no credential.
    DomainDecision {
        /// The domain request's id.
        id: u64,
        /// The decision (allow/allow-persist/deny); no credential.
        outcome: ah_egress_broker::ApprovalOutcome,
    },
    /// A blocking **AGENT QUESTION** was answered in place on its inline card
    /// (Agent-Question-Automation M7). The agent-session loop delivers `answer`
    /// through the reused follow-up/answer channel (→ `Session::deliver`),
    /// unblocking the parked agent. `request` correlates the answer with the
    /// originating question request.
    AnswerQuestion {
        /// The originating question request id.
        request: String,
        /// The shaped answer text (the chosen option label(s), free-text, or
        /// `yes`/`no`).
        answer: String,
    },
    /// The Share popup (Session-Sharing M12) produced an intent the loop
    /// performs against the M6 mint / list / revoke endpoints: `CopyRequested`
    /// mints and yanks the permalink (via `share_copy_link`), `RefreshRequested`
    /// (re)loads the active links, `RevokeRequested(id)` revokes a link, and
    /// `Closed` dismisses the popup.
    ShareIntent(crate::view_model::share_modal::ShareModalIntent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlAction {
    Copy,
    Expand,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlFocus {
    Copy,
    Expand,
    Stop,
}

impl ControlFocus {
    pub fn from_index(index: usize) -> Self {
        match index {
            0 => ControlFocus::Stop,
            1 => ControlFocus::Copy,
            2 => ControlFocus::Expand,
            _ => ControlFocus::Copy, // fallback
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusArea {
    Timeline,
    Control(ControlFocus),
    Instructions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputModalKind {
    Text,
    Stderr,
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputModal {
    pub kind: OutputModalKind,
    pub title: String,
    pub body: String,
}

/// How many cards the last render showed in the timeline. Atomic so the view
/// model stays `Sync` while the view records it through a shared reference;
/// a clone copies the value.
#[derive(Debug, Default)]
struct ShownCards(std::sync::atomic::AtomicUsize);

impl ShownCards {
    fn get(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set(&self, cards: usize) {
        self.0.store(cards, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Clone for ShownCards {
    fn clone(&self) -> Self {
        Self(std::sync::atomic::AtomicUsize::new(self.get()))
    }
}

#[derive(Clone)]
pub struct AgentSessionViewModel {
    title: String,
    activity: Vec<AgentActivityRow>,
    scroll: usize,
    viewport_rows: usize,
    /// How many cards the last render showed in the timeline: what a screen
    /// step (PageUp, PageDown) moves by ([`Self::screen_cards`]).
    shown_cards: ShownCards,
    auto_follow: bool,
    fork_index: Option<usize>,
    show_fork_tooltip: bool,
    selected: Option<usize>,
    focus: FocusArea,
    input_state: InputState,
    settings: Settings,
    task_entry: TaskEntryViewModel,
    theme: crate::theme::Theme,
    /// A pinned `N% ctx` figure, set by [`Self::set_context_percent`] for
    /// renders that have no usage feed (the color-threshold goldens); it
    /// wins over the ledger's figure.
    context_percent_override: Option<u8>,
    search_query: Option<String>,
    search_matches: Vec<usize>,
    search_cursor: Option<usize>,
    /// Whether search mode is active (search overlay is visible).
    /// When active, the footer is replaced with the search input box.
    search_active: bool,
    /// Scroll position saved when entering search mode.
    /// Used to restore the original position when search is cancelled with Esc.
    pre_search_scroll: Option<usize>,
    /// Selection position saved when entering search mode.
    /// Used to restore the original selection when search is cancelled with Esc.
    pre_search_selected: Option<usize>,
    output_modal: Option<OutputModal>,
    /// Active sudo-broker approval dialog (M4), if the broker has escalated a
    /// privileged command and is blocked awaiting a human decision. Rendered as
    /// a centered overlay (like `output_modal`); takes priority over all other
    /// input while present.
    sudo_approval: Option<crate::view_model::sudo_approval_model::SudoApprovalViewModel>,
    /// Active egress-broker domain-approval dialog (EG1), if the broker has
    /// received an `ah agent request-domain` call for a not-yet-allowlisted host
    /// and is blocked awaiting a human decision. Rendered as a centered overlay
    /// like `sudo_approval`; the two are surfaced one at a time (see
    /// `handle_key_with_minor_modes`).
    domain_approval: Option<crate::view_model::domain_approval_model::DomainApprovalViewModel>,
    /// The session id this view is watching, when known. Required to open the
    /// Share popup (Session-Sharing M12); the popup mints against this id.
    session_id: Option<String>,
    /// Active **Share popup** (Session-Sharing M12), opened by the
    /// `share-session` operation (default `Ctrl+Alt+S`). Rendered as a centered
    /// overlay like `sudo_approval`; takes priority over timeline input while
    /// present.
    share_modal: Option<crate::view_model::share_modal::ShareModalViewModel>,
    /// Index into `activity` of the inline **AGENT QUESTION** card currently
    /// being answered in place (Agent-Question-Automation M7). When `Some`, keys
    /// route into the question-answering minor mode (choice navigation /
    /// free-text entry / y-n) rather than the normal timeline navigation, and
    /// the card is drawn as focused. `None` when no question is being answered.
    answering: Option<usize>,
    /// Whether to show the task entry card. When false (non-interactive mode),
    /// the task entry is hidden and only agent activity rows are displayed.
    show_task_entry: bool,
    /// Whether the hero card is "docked" at the bottom of the viewport.
    ///
    /// When the user scrolls up and the hero card goes out of view, it becomes
    /// "docked" and is rendered in a fixed position immediately above the
    /// Instructions Card. The user can "undock" to return to normal view.
    is_hero_docked: bool,
    /// Whether the context files sidebar is visible
    context_sidebar_visible: bool,
    /// List of files currently in context
    context_files: Vec<ContextFileInfo>,
    /// The session's usage source (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ3): its usage ledger (LRC-AREQ1) and the context occupancy
    /// and breakdown built from it (LRC-AREQ3), what the status row's
    /// `N% ctx`, the native views' breakdown popup and the `F2` context
    /// sidebar all show.
    usage: crate::view_model::context_breakdown::SessionUsage,
    /// Prevented-halts count for this session as the session's host published
    /// it (`specs/Prevented-Halts-Metric.md` PHM-AREQ1), surfaced by the
    /// footer "N halts prevented" indicator.
    ///
    /// Adopted from `SessionEvent::PreventedHalts` in
    /// [`Self::handle_session_event`] and from nowhere else: this view model
    /// counts no events, so the rule lives only in
    /// `ah_analytics::PreventedHaltsDerivation`.
    halts_prevented: usize,
    /// The leaves of [`Self::halts_prevented`], as the session's host
    /// published them with it (`specs/Prevented-Halts-Metric.md` §
    /// "Publication of the leaves"); adopted in the same place and nowhere
    /// else.
    halts_leaves: Vec<ah_domain_types::PreventedHaltLeafCount>,
    /// Aggregated snapshot disk footprint (Session-Analytics M2), surfaced by
    /// the footer "N changes recorded · S MB" indicator.
    snapshot_footprint: ah_rest_api_contract::types::SessionSnapshotFootprint,
    /// Optional override for "now" used when computing elapsed time during rendering.
    /// When `Some`, the render layer uses this instant instead of `clock.now()`,
    /// making snapshot tests deterministic (no timer flicker between 00:00 and 00:01).
    render_now: Option<std::time::Instant>,
    /// Time source used for every `Instant` captured by the view model:
    /// `start_time`/`end_time` on activity rows (via `process_activity_event_with_clock`)
    /// and the fallback for `render_now` when no explicit override is set.
    /// In production this is [`SystemClock`]; scenario tests install
    /// [`crate::clock::ManualClock`] so snapshots are deterministic.
    clock: Arc<dyn Clock>,
    /// Bound on the retained activity timeline (Session-Viewer-UI-Extensions M1).
    /// Applied by [`AgentSessionViewModel::handle_session_event`] and the catch-up
    /// hydration path when folding events into rows. Defaults to
    /// [`AGENT_ACTIVITY_RETAIN_MAX`]; the dashboard mini-preview's
    /// `Settings::activity_rows` is intentionally *not* used here because the
    /// full Agent Activity UI keeps a scrollable history.
    activity_retain_max: usize,
    /// Whether to render the footer runtime UI-switch affordance
    /// (Session-Viewer-UI-Extensions M2). Only the switchable session loop
    /// enables it; standalone renders (dashboard preview, snapshot goldens)
    /// leave it off so the footer is unchanged.
    show_switch_affordance: bool,

    /// The footer runtime UI-switch affordance label (e.g. `F4 Switch to Codex TUI`).
    /// Computed with the dynamically-resolved key hint and recorded agent name by
    /// the switchable session loop; empty until that loop sets it. Only rendered
    /// when `show_switch_affordance` is enabled.
    switch_affordance_label: String,

    /// The switch affordance's short form (`Claude TUI`), drawn when the
    /// status row is too narrow for the full label
    /// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow").
    switch_affordance_short: String,

    /// Whether the session takes filesystem snapshots: the footer shows the
    /// changes segment only when it does (SVSB-AREQ1).
    fs_snapshot_mode: crate::view_model::session_indicators::FsSnapshotMode,

    /// Passive, non-interactive footer label naming the bridged ACP agent in
    /// structured-only sessions (no native view), formatted `<Agent> (ACP)`.
    /// Computed by the switchable session loop; empty when this is not an ACP
    /// session. Rendered in the footer's right slot **only** when
    /// `show_switch_affordance` is off (the two are mutually exclusive), and it
    /// registers no hit zone — clicking it does nothing.
    acp_info_label: String,

    /// The live recorder's relay notice, shown at the left of the footer while
    /// the relay is degraded (`specs/ah-agent-record.md` § "Relay guarantees").
    /// The status row's configured templates, with their priorities
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8).
    status_template: crate::view::status_bar::StatusTemplateState,
    /// The widgets Extensions contribute to the status row (SVSB-AREQ9).
    contributed_widgets: crate::view_model::contributed_widgets::ContributedWidgets,
    relay_notice: Option<String>,

    /// Whether the `?` keyboard-shortcut help modal is open. The footer no longer
    /// carries inline shortcut chips (F1/F2/Alt/Ctrl); pressing `?` opens this
    /// modal listing every session-viewer control, with key labels sourced from
    /// the live keymap so user overrides show correctly.
    show_shortcut_help: bool,
    /// The shortcut widgets the status row offers and the keys they show
    /// (SVSB-AREQ14): `? All shortcuts` alone outside the live recorder,
    /// whose switchable session sets the same widgets as its native view's.
    status_shortcuts: crate::view::status_bar::StatusShortcuts,
    /// What the status row says about the last inbox step whose focus
    /// command failed (§ External focus commands).
    navigation_notice: Option<String>,
    /// What the status row says about a launch prompt the recorder did not
    /// type (`specs/Configuration.md` § "The launch prompt of an `assembly`
    /// launch").
    launch_prompt_notice: Option<String>,
    /// The presentation level (AFP-AREQ4): 0 Summary … 3 Everything.
    verbosity: u8,
    /// The groups the reader expanded, by their first member's index.
    expanded_groups: std::collections::HashSet<usize>,
    /// The cards the reader opened in place (AAT-AREQ2), by row index.
    opened_cards: std::collections::HashSet<usize>,
    /// Each finished tool's output, by its execution id, for its card's body.
    tool_outputs: std::collections::HashMap<String, String>,
    /// The tasks the agent gave its sub-agents (a `Task`'s prompt, a
    /// `spawn_agent`'s message): a recording also carries each as the
    /// sub-agent's first user turn, which the native client shows on the
    /// tool, not as the user's (AAT-AREQ5).
    sub_agent_tasks: std::collections::HashSet<String>,
    /// What a tool's card shows of its input before its output: a written
    /// file, an edit's text, a sub-agent's task (AAT-AREQ4).
    tool_previews: std::collections::HashMap<String, String>,
    /// An instant of the view model's clock and the wall-clock time it
    /// stands for, from which a card's header shows its time (`HH:MM`).
    /// `None`: no card shows a time.
    wall_anchor: Option<(std::time::Instant, std::time::SystemTime)>,
    /// The stage's marks on event text, placed on the cards that show it
    /// (`specs/Clickable-Identifiers.md`, "TUI Agent Activity view").
    event_marks: crate::view_model::event_text_marks::EventTextMarks,
    /// Whether file marks on cards open their file on a click
    /// (`session-viewer.click-to-open`, as for the native view).
    click_to_open_enabled: bool,
}

/// Mouse actions produced by hit testing in the Agent Activity view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSessionMouseAction {
    /// Copy button on a specific card (by index in visible order, hero uses `usize::MAX`)
    Copy(usize),
    /// Expand button on a specific card (by index in visible order, hero uses `usize::MAX`)
    Expand(usize),
    /// Stop button on a running tool card
    Stop(usize),
    /// Click on a card's header row: open or close the card in place
    /// (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ2).
    ToggleCard(usize),
    /// Fork tooltip click between cards (target index represents insert position)
    ForkHere(usize),
    /// Footer switch affordance click — flip to the native SessionViewer TUI
    /// (Session-Viewer-UI-Extensions M2).
    SwitchUi,
    /// Click on `N% ctx`: open the context breakdown
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3). The switchable
    /// session opens its popup; a standalone Activity view shows the same
    /// content in its context sidebar.
    OpenContextBreakdown,
    /// Click on the cost or the spending-rate segment: open the cost popup
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ6, SVSB-AREQ10), which
    /// the switchable session draws over either view.
    OpenCostPopup,
    /// Click on the runway segment: open the account popup (SVSB-AREQ7),
    /// which the switchable session draws over either view.
    OpenAccountPopup,
    /// Click on the halts indicator: open the halts popup (SVSB-AREQ19),
    /// which the switchable session draws over either view.
    OpenHaltsPopup,
    /// Click on a contributed status row widget with an action (SVSB-AREQ9):
    /// the index of its name among the template's contributed widgets
    /// ([`crate::view::status_bar::StatusTemplate::contributed_names`]). The
    /// switchable session runs the action the widget's plugin declared.
    ContributedWidget(usize),
    /// Click on `Alt+] Next in inbox` (SVSB-AREQ14).
    InboxNext,
    /// Click on the bell (SVSB-AREQ14, operator decision Q1 of 2026-11-21):
    /// the inbox list.
    OpenInbox,
    /// Click on `<key> New conversation` (SVSB-AREQ14).
    NewConversation,
    /// Click on `<key> All shortcuts` (SVSB-AREQ14): the `?` help modal.
    ShowAllShortcuts,
    /// Click on the leader caption (SVSB-AREQ14): leader mode.
    EnterLeader,
    /// Click on a `tools` chip (SVSB-AREQ13): open the workspace tool, or
    /// focus the one already open, as its key does (TWT-AREQ2). The
    /// switchable session, which owns the workspace tools port, takes it.
    OpenWorkspaceTool(crate::workspace_tools::WorkspaceTool),
    /// Click on a file mark of the annotation stage on a card's text
    /// (`specs/Clickable-Identifiers.md`, CLK-AREQ1): the card's row index,
    /// the line of event text the card shows that the mark is on (in the
    /// card's lines before it wraps them,
    /// `crate::view::agent_session_view::card_event_lines`), and the mark's
    /// index among that line's marks. The switchable session opens it as the
    /// native view opens a file mark.
    OpenEventMark { card: usize, line: u16, mark: u16 },
}

/// Minor-mode table for the Agent Activity timeline. Public so the runtime
/// UI-switch resolver (`crate::switchable`) can confirm the
/// `ToggleAgentActivityUi` operation is resolved through this model's table
/// (Session-Viewer-UI-Extensions M2).
pub static ACTIVITY_NAV_MODE: crate::view_model::input::InputMinorMode =
    crate::view_model::input::InputMinorMode::new(&[
        KeyboardOperation::MoveToNextLine,
        KeyboardOperation::MoveToPreviousLine,
        KeyboardOperation::MoveToNextField,
        KeyboardOperation::MoveToPreviousField,
        KeyboardOperation::MoveToNextSnapshot,
        KeyboardOperation::MoveToPreviousSnapshot,
        KeyboardOperation::ScrollUpOneScreen,
        KeyboardOperation::ScrollDownOneScreen,
        KeyboardOperation::MoveToBeginningOfDocument,
        KeyboardOperation::MoveToEndOfDocument,
        KeyboardOperation::DismissOverlay,
        KeyboardOperation::ActivateCurrentItem,
        // F1 returns to the dashboard grid. In the AgentSessionView (rendered
        // inside the dashboard TUI), this produces QuitRequested which exits
        // the agent detail view. The footer already advertises "F1 Dashboard".
        KeyboardOperation::FocusDashboard,
        KeyboardOperation::ToggleContextSidebar,
        KeyboardOperation::CycleVerbosity,
        // Runtime switch to the native SessionViewer TUI (M2).
        KeyboardOperation::ToggleAgentActivityUi,
        // Status-bar view switcher sub-menu + tool-execution follower pane
        // (Session-Viewer-UI-Extensions M3), resolved in the Agent Activity UI.
        KeyboardOperation::OpenViewSwitcher,
        KeyboardOperation::ShowExecutionFollower,
        // Open the Share popup for this session (Session-Sharing M12).
        KeyboardOperation::ShareSession,
    ]);

impl AgentSessionViewModel {
    pub fn new<S: Into<String>>(
        title: S,
        activity: Vec<AgentActivityRow>,
        viewport_rows: usize,
        settings: Settings,
        autocomplete: Option<
            std::sync::Arc<crate::view_model::autocomplete::AutocompleteDependencies>,
        >,
        theme: crate::theme::Theme,
    ) -> Self {
        let task_entry = build_task_entry(autocomplete, &theme);
        Self {
            title: title.into(),
            activity,
            scroll: 0,
            viewport_rows,
            shown_cards: ShownCards::default(),
            auto_follow: true,
            fork_index: None,
            show_fork_tooltip: false,
            selected: None,
            // Default focus to the task entry (Instructions) so users can immediately type
            focus: FocusArea::Instructions,
            input_state: InputState::default(),
            settings,
            task_entry,
            theme,
            context_percent_override: None,
            search_query: None,
            search_matches: Vec::new(),
            search_cursor: None,
            search_active: false,
            pre_search_scroll: None,
            pre_search_selected: None,
            output_modal: None,
            sudo_approval: None,
            domain_approval: None,
            session_id: None,
            share_modal: None,
            answering: None,
            show_task_entry: true, // Default to showing task entry
            is_hero_docked: false, // Hero card starts undocked
            context_sidebar_visible: false,
            context_files: Vec::new(),
            usage: Default::default(),
            halts_prevented: 0,
            halts_leaves: Vec::new(),
            snapshot_footprint: ah_rest_api_contract::types::SessionSnapshotFootprint::default(),
            render_now: None,
            clock: Arc::new(SystemClock),
            activity_retain_max: AGENT_ACTIVITY_RETAIN_MAX,
            show_switch_affordance: false,
            switch_affordance_label: String::new(),
            switch_affordance_short: String::new(),
            fs_snapshot_mode: Default::default(),
            acp_info_label: String::new(),
            relay_notice: None,
            status_template: Default::default(),
            contributed_widgets: Default::default(),
            show_shortcut_help: false,
            status_shortcuts: crate::view::status_bar::StatusShortcuts::without_leader(None),
            navigation_notice: None,
            launch_prompt_notice: None,
            verbosity: initial_verbosity(),
            expanded_groups: Default::default(),
            opened_cards: Default::default(),
            tool_outputs: Default::default(),
            sub_agent_tasks: Default::default(),
            tool_previews: Default::default(),
            wall_anchor: None,
            event_marks: Default::default(),
            click_to_open_enabled: false,
        }
    }

    /// Enable/disable the footer runtime UI-switch affordance
    /// (Session-Viewer-UI-Extensions M2). Enabled by the switchable session loop.
    pub fn set_show_switch_affordance(&mut self, show: bool) {
        self.show_switch_affordance = show;
    }

    /// Whether the footer runtime UI-switch affordance should render.
    pub fn show_switch_affordance(&self) -> bool {
        self.show_switch_affordance
    }

    /// Set the footer runtime UI-switch affordance label (computed with the
    /// dynamically-resolved key hint + recorded agent name by the switchable
    /// session loop).
    pub fn set_switch_affordance_label(&mut self, label: impl Into<String>) {
        self.switch_affordance_label = label.into();
    }

    /// The footer runtime UI-switch affordance label.
    pub fn switch_affordance_label(&self) -> &str {
        &self.switch_affordance_label
    }

    /// Set the switch affordance's short form (`<agent> TUI`).
    pub fn set_switch_affordance_short(&mut self, label: impl Into<String>) {
        self.switch_affordance_short = label.into();
    }

    /// The switch affordance's short form.
    pub fn switch_affordance_short(&self) -> &str {
        &self.switch_affordance_short
    }

    /// Set whether the session takes filesystem snapshots (SVSB-AREQ1).
    pub fn set_fs_snapshot_mode(
        &mut self,
        mode: crate::view_model::session_indicators::FsSnapshotMode,
    ) {
        self.fs_snapshot_mode = mode;
    }

    /// Set the passive ACP-agent footer label (`<Agent> (ACP)`) for
    /// structured-only sessions. Set by the switchable session loop; empty for
    /// non-ACP sessions.
    pub fn set_acp_info_label(&mut self, label: impl Into<String>) {
        self.acp_info_label = label.into();
    }

    /// The passive ACP-agent footer label. Empty when this is not a
    /// structured-only ACP session.
    pub fn acp_info_label(&self) -> &str {
        &self.acp_info_label
    }

    /// Set the live recorder's relay notice (`None` clears it).
    pub fn set_relay_notice(&mut self, notice: Option<String>) {
        self.relay_notice = notice;
    }

    /// Apply the status row's configured layout (`tui.status-bar.template`,
    /// `template-activity`; SVSB-AREQ8, SVSB-AREQ15).
    /// The announcement of a rejected template survives setting the same
    /// layout again.
    pub fn set_status_bar_layout(&mut self, layout: crate::view::status_bar::StatusBarLayout) {
        if self.status_template.layout() != &layout {
            self.status_template = crate::view::status_bar::StatusTemplateState::new(layout);
        }
    }

    /// The status row's template state.
    pub fn status_template(&self) -> &crate::view::status_bar::StatusTemplateState {
        &self.status_template
    }

    /// The shortcut widgets the status row offers (SVSB-AREQ14).
    pub fn status_shortcuts(&self) -> &crate::view::status_bar::StatusShortcuts {
        &self.status_shortcuts
    }

    /// The notice of the last inbox step whose focus command failed.
    pub fn navigation_notice(&self) -> Option<&str> {
        self.navigation_notice.as_deref()
    }

    /// Set (or clear) the notice of the last inbox step.
    pub fn set_navigation_notice(&mut self, notice: Option<String>) {
        self.navigation_notice = notice;
    }

    /// The notice of a launch prompt the recorder did not type.
    pub fn launch_prompt_notice(&self) -> Option<&str> {
        self.launch_prompt_notice.as_deref()
    }

    /// Set (or clear) the notice of a launch prompt the recorder did not
    /// type.
    pub fn set_launch_prompt_notice(&mut self, notice: Option<String>) {
        self.launch_prompt_notice = notice;
    }

    /// Set the shortcut widgets the status row offers (SVSB-AREQ14).
    pub fn set_status_shortcuts(&mut self, shortcuts: crate::view::status_bar::StatusShortcuts) {
        self.status_shortcuts = shortcuts;
    }

    /// Set the contributed widgets the status row may show (SVSB-AREQ9).
    pub fn set_contributed_widgets(
        &mut self,
        widgets: crate::view_model::contributed_widgets::ContributedWidgets,
    ) {
        self.contributed_widgets = widgets;
    }

    /// The contributed widgets the status row may show.
    pub fn contributed_widgets(
        &self,
    ) -> &crate::view_model::contributed_widgets::ContributedWidgets {
        &self.contributed_widgets
    }

    /// The live recorder's relay notice, if the relay is degraded.
    pub fn relay_notice(&self) -> Option<&str> {
        self.relay_notice.as_deref()
    }

    /// Override the retained-timeline bound (Session-Viewer-UI-Extensions M1).
    /// Defaults to [`AGENT_ACTIVITY_RETAIN_MAX`].
    pub fn set_activity_retain_max(&mut self, max: usize) {
        self.activity_retain_max = max.max(1);
    }

    /// The current retained-timeline bound.
    pub fn activity_retain_max(&self) -> usize {
        self.activity_retain_max
    }

    /// Set the prevented-halts count surfaced by the footer indicator.
    ///
    /// The only production caller is [`Self::handle_session_event`], adopting
    /// the count the session's host published
    /// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1). Nothing in this crate
    /// derives the number.
    pub fn set_halts_prevented(&mut self, count: usize) {
        self.halts_prevented = count;
    }

    /// Adopt the leaves of the published prevented-halts level, as
    /// [`Self::set_halts_prevented`] adopts its count.
    pub fn set_halts_leaves(&mut self, leaves: Vec<ah_domain_types::PreventedHaltLeafCount>) {
        self.halts_leaves = leaves;
    }

    /// Adopt the aggregated snapshot disk footprint (Session-Analytics M2) that
    /// drives the "N changes recorded · S MB" footer indicator.
    pub fn set_snapshot_footprint(
        &mut self,
        footprint: ah_rest_api_contract::types::SessionSnapshotFootprint,
    ) {
        self.snapshot_footprint = footprint;
    }

    /// Derive the render-ready footer session-health indicators from model
    /// state, mirroring the native views' status row: the changes segment
    /// follows the snapshot mode (SVSB-AREQ1) and the row shows no scroll
    /// position (SVSB-AREQ2).
    pub fn footer_indicators(
        &self,
    ) -> crate::view_model::session_indicators::SessionIndicatorsViewModel {
        crate::view_model::session_indicators::SessionIndicatorsViewModel::derive(
            self.halts_prevented,
            self.snapshot_footprint.snapshot_count as usize,
            self.snapshot_footprint.total_nominal_bytes,
            self.fs_snapshot_mode,
        )
        .with_halts_leaves(self.halts_leaves.clone())
    }

    /// Override the "now" instant used for elapsed-time display during rendering.
    /// Set to `Some(instant)` to freeze time (useful in snapshot tests).
    pub fn set_render_now(&mut self, now: Option<std::time::Instant>) {
        self.render_now = now;
    }

    /// Returns the render-time override, if set.
    pub fn render_now(&self) -> Option<std::time::Instant> {
        self.render_now
    }

    /// Install a custom time source.
    ///
    /// All subsequent `Instant` captures during event handling
    /// (`start_time`, `end_time`, optimistic-input `timestamp`) and the
    /// fallback for `render_now` will come from this clock. Used by
    /// scenario tests to make goldens deterministic.
    pub fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    /// Returns the current "now" used by the renderer when no explicit
    /// `render_now` override is set. This is the same source from which
    /// `start_time` on activity rows is captured, so elapsed-time math
    /// in tests is consistent.
    pub fn clock_now(&self) -> std::time::Instant {
        self.clock.now()
    }

    /// Set whether the task entry card should be shown.
    pub fn set_show_task_entry(&mut self, show: bool) {
        self.show_task_entry = show;
        // When hiding task entry, switch focus to timeline if currently on instructions
        if !show && self.focus == FocusArea::Instructions {
            self.focus = FocusArea::Timeline;
        }
    }

    /// Returns whether the task entry card should be shown.
    pub fn show_task_entry(&self) -> bool {
        self.show_task_entry
    }

    /// Returns whether the hero card is docked at the bottom of the viewport.
    ///
    /// When the hero card is docked, it appears in a fixed position above the
    /// Instructions Card, allowing the user to see other cards while the
    /// currently running command remains visible.
    pub fn is_hero_docked(&self) -> bool {
        self.is_hero_docked
    }

    /// Sets the hero card docking state.
    ///
    /// Call this when:
    /// - User scrolls up and hero would go out of view: set to true (dock)
    /// - User activates "undock" action or scrolls to end: set to false (undock)
    pub fn set_hero_docked(&mut self, docked: bool) {
        self.is_hero_docked = docked;
    }

    /// Append a new activity row, respecting auto-follow state.
    pub fn push_row(&mut self, row: AgentActivityRow) {
        self.activity.push(row);
        let last_idx = self.activity.len().saturating_sub(1);
        if self.auto_follow {
            self.scroll_to_end();
            if self.selected.is_some() {
                self.selected = Some(last_idx);
            }
        }
    }

    /// Remove the user's card whose text is `content` (the newest such),
    /// keeping every index-keyed state on the rows it was on.
    fn drop_user_row(&mut self, content: &str) {
        if content.is_empty() {
            return;
        }
        let Some(at) = self.activity.iter().rposition(|row| {
            matches!(row, AgentActivityRow::UserInput { content: text, .. } if text.trim() == content)
        }) else {
            return;
        };
        self.activity.remove(at);
        let shift = |index: usize| if index > at { index - 1 } else { index };
        self.opened_cards =
            self.opened_cards.iter().filter(|i| **i != at).map(|i| shift(*i)).collect();
        self.expanded_groups =
            self.expanded_groups.iter().filter(|i| **i != at).map(|i| shift(*i)).collect();
        self.selected = match self.selected {
            Some(i) if i == at => None,
            other => other.map(shift),
        };
        self.clamp_scroll();
    }

    /// Process a raw SessionEvent (from ACP/SSE) and update the view model.
    pub fn handle_session_event(&mut self, event: &SessionEvent) -> bool {
        // A tool's output, which its card's body shows (AAT-AREQ2, AAT-AREQ4:
        // the native clients show it, not only its last line).
        if let SessionEvent::ToolResult {
            tool_name,
            tool_execution_id,
            tool_output,
            ..
        } = event
        {
            let body = tool_output_display(tool_name, tool_output);
            if !body.trim().is_empty() {
                let shown = match self.tool_previews.get(tool_execution_id) {
                    Some(preview) => format!("{preview}\n{body}"),
                    None => body,
                };
                self.tool_outputs.insert(tool_execution_id.clone(), shown);
            }
        }
        if let SessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            ..
        } = event
        {
            if let Some(preview) = tool_input_preview(tool_name, tool_args) {
                self.tool_outputs.insert(tool_execution_id.clone(), preview.clone());
                self.tool_previews.insert(tool_execution_id.clone(), preview);
            }
            // A sub-agent's first turn the recording stamped before the
            // tool that gave it is that tool's, not the user's.
            for key in ["prompt", "message"] {
                if let Some(task) = tool_args.get(key).and_then(|v| v.as_str()) {
                    self.drop_user_row(task.trim());
                }
            }
            for key in ["prompt", "message"] {
                if let Some(task) = tool_args.get(key).and_then(|v| v.as_str()) {
                    if !task.trim().is_empty() {
                        self.sub_agent_tasks.insert(task.trim().to_string());
                    }
                }
            }
        }
        if let SessionEvent::UserInput { content, .. } = event {
            // A background task's notification is shown under its task, as
            // Claude Code shows `Agent "…" finished` (AAT-AREQ5).
            if let Some((tool_use_id, summary)) =
                crate::view_model::task_execution::task_notification(content)
            {
                let output = self.tool_outputs.entry(tool_use_id).or_default();
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&summary);
                return true;
            }
            // A sub-agent's task is shown on the tool that gave it.
            if self.sub_agent_tasks.contains(content.trim()) {
                return false;
            }
        }
        // Also handle ContextFiles events to populate the sidebar
        if let SessionEvent::ContextFiles {
            kind,
            files_json,
            total_count,
            ..
        } = event
        {
            self.apply_context_files_event(kind, files_json, *total_count);
        }
        // The session host's published prevented-halts count
        // (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): adopted as the
        // footer indicator's number and nothing else. This view counts no
        // events — the publication IS the count — so the display layer cannot
        // drift from `ah_analytics::PreventedHaltsDerivation`. Not a timeline
        // item, so the fold below never sees it.
        if let SessionEvent::PreventedHalts { count, leaves, .. } = event {
            let changed = self.halts_prevented != *count as usize || self.halts_leaves != *leaves;
            self.set_halts_prevented(*count as usize);
            self.set_halts_leaves(leaves.clone());
            return changed;
        }
        // A usage record feeds the usage ledger, whichever source the events
        // come from (the live recorder, the daemon or the hub's stream, a
        // recording); it is not a timeline item. A `TurnComplete`'s token
        // counts do not move `N% ctx`: the occupancy is the last main
        // request's usage record, not a sum over turns
        // (`specs/LLM-Request-Capture.md` LRC-AREQ3).
        if let Some(changed) = self.usage.ingest_event(event) {
            return changed;
        }
        if process_activity_event_with_clock(
            &mut self.activity,
            event,
            self.activity_retain_max,
            &*self.clock,
        ) {
            // Activity entries may have been trimmed from the front (eviction of
            // old rows when the max-rows limit is exceeded). Clamp the scroll
            // offset so it never points past the end of the list.
            self.clamp_scroll();
            if self.auto_follow {
                self.scroll_to_end();
                // If we are auto-following, keep the selection at the end if it was there
                if let Some(selected) = self.selected {
                    if selected == self.activity.len().saturating_sub(2) {
                        self.selected = Some(self.activity.len().saturating_sub(1));
                    }
                }
            }
            return true;
        }
        false
    }

    /// Declare that a usage feed serves this session (the live recorder's),
    /// so the status row shows `N% ctx` from the start, 0% until the first
    /// main request completes (SVSB-AREQ3).
    pub fn attach_usage_source(&mut self) {
        self.usage.attach();
    }

    /// The session's usage records as this view received them, each provider
    /// request once (LRC-AREQ1).
    pub fn usage_ledger(&self) -> &ah_llm_usage::UsageLedger {
        self.usage.ledger()
    }

    /// The context occupancy and breakdown: what the status row's `N% ctx`,
    /// the native breakdown popup and the `F2` context sidebar show.
    pub fn context_breakdown(
        &self,
    ) -> &crate::view_model::context_breakdown::ContextBreakdownViewModel {
        self.usage.breakdown()
    }

    /// The view's usage source: the ledger, the breakdown and the session
    /// cost (SVSB-AREQ3, SVSB-AREQ6).
    pub fn session_usage(&self) -> &crate::view_model::context_breakdown::SessionUsage {
        &self.usage
    }

    /// See [`Self::session_usage`]: for the cost view's settings (the shown
    /// figure, the rate window, a pinned clock in tests).
    pub fn session_usage_mut(&mut self) -> &mut crate::view_model::context_breakdown::SessionUsage {
        &mut self.usage
    }

    /// The cost and spending-rate segments while a usage source is attached
    /// (SVSB-AREQ6, SVSB-AREQ10); `None` hides both.
    pub fn cost_segment(&self) -> Option<crate::view_model::context_breakdown::CostSegment> {
        self.usage.cost_segment()
    }

    /// The runway segment while the hub serves the session's account a runway
    /// or a reset (SVSB-AREQ7); `None` hides it.
    pub fn runway_segment(&self) -> Option<crate::view_model::account_popup::RunwaySegment> {
        self.usage.runway_segment()
    }

    /// The usage source behind [`Self::context_breakdown`], with the state of
    /// the endpoint the breakdown's further rows come from (LRC-AREQ4): what the
    /// popup and the sidebar draw.
    pub fn context_usage(&self) -> &crate::view_model::context_breakdown::SessionUsage {
        &self.usage
    }

    /// Ask `source` for the context breakdown whenever the popup or the
    /// sidebar opens (LRC-AREQ4).
    pub fn set_context_source(
        &mut self,
        source: std::sync::Arc<dyn crate::view_model::context_endpoint::ContextBreakdownSource>,
    ) {
        self.usage.set_context_source(source);
    }

    /// The operator opened the popup or the sidebar: ask for the breakdown of
    /// the request the figure describes, unless it is already kept.
    pub fn open_context_breakdown(&self) {
        self.usage.open_context();
    }

    /// `r`: ask for the breakdown again.
    pub fn refresh_context_breakdown(&self) {
        self.usage.refresh_context();
    }

    pub fn scroll_up(&mut self, delta: usize) {
        self.scroll = self.scroll.saturating_sub(delta);
        // Dock the hero card when scrolling up and it goes out of view.
        // The hero card is always the last activity row, so when scroll moves
        // such that it's no longer visible in the viewport, dock it.
        self.update_hero_dock_state();
    }

    pub fn scroll_down(&mut self, delta: usize) {
        self.clamp_scroll();
        let max_scroll = self.max_scroll();
        self.scroll = (self.scroll + delta).min(max_scroll);
        if self.scroll == max_scroll {
            self.auto_follow = true;
        }
        // Update dock state when scrolling down
        self.update_hero_dock_state();
    }

    pub fn scroll_to_end(&mut self) {
        // The scroll counts the rows the presentation shows (a collapsed
        // group is one), as `visible_indices` does.
        self.scroll = self.display_len().saturating_sub(self.viewport_rows);
        self.auto_follow = true;
        // Undock hero when at end of document
        self.is_hero_docked = false;
    }

    /// Update the hero card docking state based on current scroll position.
    ///
    /// The hero card (last activity row) should be docked when:
    /// 1. There is at least one activity row
    /// 2. The hero card is not visible in the current viewport
    /// 3. Auto-follow is disabled (user has scrolled away)
    fn update_hero_dock_state(&mut self) {
        if self.activity.is_empty() {
            self.is_hero_docked = false;
            return;
        }

        // The hero's place among the shown rows (a collapsed group is one).
        let hero_idx = self.display_len().saturating_sub(1);
        let viewport_end = self.scroll + self.viewport_rows;

        // Hero is out of view if its index is beyond the viewport
        let hero_out_of_view = hero_idx >= viewport_end;

        // Dock the hero when it's out of view and auto-follow is off
        self.is_hero_docked = hero_out_of_view && !self.auto_follow;
    }

    /// Clamp the scroll offset so it never exceeds the maximum valid position.
    ///
    /// Activity entries can shrink when old rows are evicted (see
    /// `process_activity_event` trimming) or when the viewport is resized.
    /// Without clamping the scroll offset becomes stale, `visible_indices()`
    /// returns an empty range, and the viewport goes blank (the "overscroll"
    /// bug observed in Codex sessions).
    fn clamp_scroll(&mut self) {
        let max_scroll = self.max_scroll();
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    pub fn set_fork_index(&mut self, idx: Option<usize>) {
        if let Some(i) = idx {
            let max = self.activity.len().saturating_sub(1);
            self.fork_index = Some(i.min(max));
        } else {
            self.fork_index = None;
        }
    }

    pub fn set_fork_tooltip(&mut self, show: bool) {
        self.show_fork_tooltip = show;
    }

    /// Explicitly select a card, clamping into valid range.
    pub fn select_card(&mut self, idx: usize) {
        if self.activity.is_empty() {
            self.selected = None;
            return;
        }
        let max = self.activity.len().saturating_sub(1);
        self.selected = Some(idx.min(max));
    }

    /// Set focus area; used by tests to reach states without mutating fields directly.
    pub fn set_focus_area(&mut self, focus: FocusArea) {
        self.focus = focus;
    }

    /// Force auto-follow on and snap scroll to end (valid state).
    pub fn ensure_auto_follow(&mut self) {
        self.scroll_to_end();
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        // The rows the presentation shows (AFP): a collapsed group is its first
        // member's index, which the view draws as the group's card.
        let display = self.display_indices();
        // Defensively clamp scroll to avoid empty ranges when activity shrank.
        let max_scroll = display.len().saturating_sub(self.screen_cards());
        let scroll = self.scroll.min(max_scroll);
        let end = (scroll + self.viewport_rows).min(display.len());
        display[scroll..end].to_vec()
    }

    /// How many cards a screen step (PageUp, PageDown) moves by: the cards
    /// the last render showed, or `viewport_rows` before a render reported
    /// them. A card takes two terminal rows or more, so a step of
    /// `viewport_rows` cards would skip the cards between two screens.
    pub fn screen_cards(&self) -> usize {
        match self.shown_cards.get() {
            0 => self.viewport_rows.max(1),
            shown => shown.min(self.viewport_rows).max(1),
        }
    }

    /// Record how many cards the render just showed in the timeline area
    /// (see [`Self::screen_cards`]). Called by the view with a shared
    /// reference, as it renders from one.
    pub fn record_shown_cards(&self, cards: usize) {
        self.shown_cards.set(cards);
    }

    /// The largest scroll offset: one screen of cards from the end, so the
    /// screen steps reach every card.
    fn max_scroll(&self) -> usize {
        self.display_len().saturating_sub(self.screen_cards())
    }

    /// How many rows the presentation shows: what the scroll counts.
    fn display_len(&self) -> usize {
        self.display_indices().len()
    }

    /// The place among the shown rows of activity row `index`: its own, or
    /// that of the collapsed group's card that holds it, else of the last
    /// shown row before it.
    fn display_position(display: &[usize], index: usize) -> usize {
        match display.binary_search(&index) {
            Ok(position) => position,
            Err(insert) => insert.saturating_sub(1),
        }
    }

    /// The activity rows in display order: a collapsed group by its first
    /// member, an expanded one by its members.
    fn display_indices(&self) -> Vec<usize> {
        use crate::view_model::activity_presentation::PresentedRow;
        let mut out = Vec::new();
        for row in self.presented_rows() {
            match row {
                PresentedRow::Row(index) => out.push(index),
                PresentedRow::Group(group) if !group.expanded => out.push(group.first),
                PresentedRow::Group(_) => {}
            }
        }
        out
    }

    /// The presented rows (specs/Activity-Feed-Presentation.md).
    pub fn presented_rows(&self) -> Vec<crate::view_model::activity_presentation::PresentedRow> {
        crate::view_model::activity_presentation::present(
            &self.activity,
            self.verbosity,
            &self.expanded_groups,
        )
    }

    /// The group (collapsed or expanded) that holds the row `index`.
    pub fn group_of(
        &self,
        index: usize,
    ) -> Option<crate::view_model::activity_presentation::GroupRow> {
        use crate::view_model::activity_presentation::PresentedRow;
        self.presented_rows().into_iter().find_map(|row| match row {
            PresentedRow::Group(group) if group.members.contains(&index) => Some(group),
            _ => None,
        })
    }

    /// The collapsed group whose card stands at row `index`, if any.
    pub fn collapsed_group_at(
        &self,
        index: usize,
    ) -> Option<crate::view_model::activity_presentation::GroupRow> {
        self.group_of(index).filter(|group| !group.expanded && group.first == index)
    }

    /// The presentation level (AFP-AREQ4).
    pub fn verbosity(&self) -> u8 {
        self.verbosity
    }

    /// Take one event of the session's wire stream for the marks on event
    /// text: an event the stage annotates records its text, an
    /// `IdentifierSpans` batch adds its marks (see
    /// [`crate::view_model::event_text_marks`]). Returns whether the marks
    /// changed.
    pub fn observe_mark_event(&mut self, event: &ah_rest_api_contract::SessionEvent) -> bool {
        self.event_marks.observe(event)
    }

    /// The stage's marks on event text.
    pub fn event_marks(&self) -> &crate::view_model::event_text_marks::EventTextMarks {
        &self.event_marks
    }

    /// Enable or disable opening file marks on cards
    /// (`session-viewer.click-to-open`).
    pub fn set_click_to_open_enabled(&mut self, enabled: bool) {
        self.click_to_open_enabled = enabled;
    }

    /// Whether file marks on cards are drawn and open on a click.
    pub fn click_to_open_enabled(&self) -> bool {
        self.click_to_open_enabled
    }

    /// Set the presentation level (AFP-AREQ4), clamped to the levels there are.
    pub fn set_verbosity(&mut self, level: u8) {
        let count = crate::view_model::activity_presentation::level_count().max(1);
        self.verbosity = level.min(count - 1);
        self.expanded_groups.clear();
    }

    /// `keys:cycle-verbosity`: Summary, Default, Detailed, Everything, again.
    pub fn cycle_verbosity(&mut self) {
        let count = crate::view_model::activity_presentation::level_count().max(1);
        self.verbosity = (self.verbosity + 1) % count;
        self.expanded_groups.clear();
        if self.auto_follow {
            self.scroll_to_end();
        }
    }

    /// Expands a collapsed group in place, or collapses an expanded one
    /// (AFP-AREQ1). `index` is any of its rows. Returns whether one did.
    pub fn toggle_group_of(&mut self, index: usize) -> bool {
        let Some(group) = self.group_of(index) else {
            return false;
        };
        if !self.expanded_groups.remove(&group.first) {
            self.expanded_groups.insert(group.first);
        }
        true
    }

    /// The output of the tool execution `id`, when it finished with some.
    pub fn tool_output(&self, id: &str) -> Option<&str> {
        self.tool_outputs.get(id).map(String::as_str)
    }

    /// Whether the card of row `index` is open (AAT-AREQ2).
    pub fn is_card_open(&self, index: usize) -> bool {
        self.opened_cards.contains(&index)
    }

    /// Open the card of row `index` in place, or close it if open; a
    /// collapsed group's card opens as its members (AFP-AREQ1). Returns
    /// whether the card is open afterwards.
    pub fn toggle_card(&mut self, index: usize) -> bool {
        if self.toggle_group_of(index) {
            return self.group_of(index).is_some_and(|group| group.expanded);
        }
        if !self.opened_cards.remove(&index) {
            self.opened_cards.insert(index);
            return true;
        }
        false
    }

    /// Collapse the expanded group that holds row `index`; returns whether
    /// one was expanded.
    pub fn collapse_group_at(&mut self, index: usize) -> bool {
        match self.group_of(index) {
            Some(group) if group.expanded => self.expanded_groups.remove(&group.first),
            _ => false,
        }
    }

    /// Open every card and expand every group: the whole session at once,
    /// as the information-parity proof reads it
    /// (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ4).
    pub fn open_all_cards(&mut self) {
        use crate::view_model::activity_presentation::PresentedRow;
        for row in self.presented_rows() {
            if let PresentedRow::Group(group) = row {
                self.expanded_groups.insert(group.first);
            }
        }
        self.opened_cards.extend(0..self.activity.len());
    }

    /// Close the card of row `index`; returns whether it was open.
    pub fn close_card(&mut self, index: usize) -> bool {
        self.opened_cards.remove(&index)
    }

    /// Anchor the cards' times: `at` on the view model's clock is the
    /// wall-clock `wall`. A replay anchors its recording's first record.
    pub fn set_wall_anchor(&mut self, at: std::time::Instant, wall: std::time::SystemTime) {
        self.wall_anchor = Some((at, wall));
    }

    /// Whether the cards' times are anchored ([`Self::set_wall_anchor`]).
    pub fn has_wall_anchor(&self) -> bool {
        self.wall_anchor.is_some()
    }

    /// The time `HH:MM` (local) an instant of the view model's clock stands
    /// for; `None` without a wall anchor.
    pub fn wall_time_label(&self, at: std::time::Instant) -> Option<String> {
        let (anchor, wall) = self.wall_anchor?;
        let time = if at >= anchor {
            wall.checked_add(at - anchor)?
        } else {
            wall.checked_sub(anchor - at)?
        };
        let local: chrono::DateTime<chrono::Local> = time.into();
        Some(local.format("%H:%M").to_string())
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = &AgentActivityRow> {
        self.visible_indices().into_iter().filter_map(|idx| self.activity.get(idx))
    }

    // --- Read-only accessors for view layer and tests ---
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Replace the header title (e.g. once the session's agent is known).
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    pub fn activity(&self) -> &[AgentActivityRow] {
        &self.activity
    }

    /// The `N` of `N% ctx` (0-100): a pinned figure
    /// ([`Self::set_context_percent`]), else the last main request's
    /// occupancy of its model's window (LRC-AREQ3), 0 before one.
    pub fn context_percent(&self) -> u8 {
        self.context_percent_override.unwrap_or_else(|| self.usage.percent())
    }

    /// `N% ctx` for the status row, or `None` when it is not shown: it is
    /// shown whenever a usage source is attached (SVSB-AREQ3), or a figure
    /// was pinned.
    pub fn context_percent_opt(&self) -> Option<u8> {
        (self.usage.attached() || self.context_percent_override.is_some())
            .then(|| self.context_percent())
    }

    /// Pin the `N% ctx` figure, for renders without a usage feed (the
    /// color-threshold goldens). It wins over the ledger's figure.
    pub fn set_context_percent(&mut self, pct: u8) {
        self.context_percent_override = Some(pct);
    }

    /// Whether the `?` shortcut-help modal is open.
    pub fn show_shortcut_help(&self) -> bool {
        self.show_shortcut_help
    }

    /// Open the `?` shortcut-help modal.
    pub fn open_shortcut_help(&mut self) {
        self.show_shortcut_help = true;
    }

    /// Close the `?` shortcut-help modal.
    pub fn close_shortcut_help(&mut self) {
        self.show_shortcut_help = false;
    }

    pub fn toggle_context_sidebar(&mut self) {
        self.context_sidebar_visible = !self.context_sidebar_visible;
        if self.context_sidebar_visible {
            // Opening the sidebar asks the endpoint for the files and parts
            // (LRC-AREQ4); the usage rows are drawn at once.
            self.usage.open_context();
        }
    }

    pub fn context_sidebar_visible(&self) -> bool {
        self.context_sidebar_visible
    }

    pub fn context_files(&self) -> &[ContextFileInfo] {
        &self.context_files
    }

    pub fn context_file_count(&self) -> usize {
        self.context_files.len()
    }

    /// Update context files from a ContextFiles SSE event.
    pub fn apply_context_files_event(&mut self, kind: &str, files_json: &str, total_count: u32) {
        #[derive(serde::Deserialize)]
        struct RawFile {
            path: String,
            #[serde(default)]
            reason: String,
        }
        let parsed: Vec<RawFile> = serde_json::from_str(files_json).unwrap_or_default();
        match kind {
            "snapshot" => {
                self.context_files = parsed
                    .into_iter()
                    .map(|f| ContextFileInfo {
                        path: f.path,
                        reason: f.reason,
                    })
                    .collect();
            }
            "added" => {
                for f in parsed {
                    if !self.context_files.iter().any(|c| c.path == f.path) {
                        self.context_files.push(ContextFileInfo {
                            path: f.path,
                            reason: f.reason,
                        });
                    }
                }
            }
            "removed" => {
                let paths: Vec<String> = parsed.into_iter().map(|f| f.path).collect();
                self.context_files.retain(|c| !paths.contains(&c.path));
            }
            _ => {}
        }
        let _ = total_count; // total_count is informational; we derive count from files vec
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn viewport_rows(&self) -> usize {
        self.viewport_rows
    }

    pub fn auto_follow(&self) -> bool {
        self.auto_follow
    }

    pub fn fork_index(&self) -> Option<usize> {
        self.fork_index
    }

    /// Returns the fork point index (alias for fork_index for API consistency).
    ///
    /// This is an alias for `fork_index()` that matches the spec naming convention.
    pub fn fork_point_index(&self) -> Option<usize> {
        self.fork_index
    }

    /// Set the fork point index (alias for set_fork_index for API consistency).
    ///
    /// This is an alias for `set_fork_index()` that matches the spec naming convention.
    pub fn set_fork_point(&mut self, index: Option<usize>) {
        self.set_fork_index(index);
    }

    /// Check if an event at the given index should be rendered dimmed.
    ///
    /// An event is dimmed in two scenarios:
    /// 1. **Fork-point dimming**: When a fork_index is set, events at index >= fork_index are dimmed
    /// 2. **Scroll-up dimming**: When auto_follow is false (user scrolled up), all timeline events are dimmed
    ///
    /// This method provides a single source of truth for dimming logic, used by both
    /// the view layer for rendering and tests for verification.
    ///
    /// # Arguments
    ///
    /// * `index` - The index of the event in the activity list
    ///
    /// # Returns
    ///
    /// `true` if the event should be rendered with dim colors (dim_text, dim_border)
    pub fn is_event_dimmed(&self, index: usize) -> bool {
        // Dimmed if user has scrolled up (not auto-following)
        if !self.auto_follow {
            return true;
        }
        // Dimmed if event is at or below the fork point
        if let Some(fork) = self.fork_index {
            return index >= fork;
        }
        false
    }

    pub fn show_fork_tooltip(&self) -> bool {
        self.show_fork_tooltip
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn focus(&self) -> FocusArea {
        self.focus
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn theme(&self) -> &crate::theme::Theme {
        &self.theme
    }

    pub fn set_search_query<S: Into<String>>(&mut self, query: S) {
        let query_str = query.into();
        self.search_query = if query_str.is_empty() {
            None
        } else {
            Some(query_str)
        };
        // Recompute matches when query changes
        self.search_matches = self.compute_matches();
        // Reset cursor to first match if there are any
        self.search_cursor = if self.search_matches.is_empty() {
            None
        } else {
            Some(0)
        };
        // Navigate to first match if found
        if let Some(cursor) = self.search_cursor {
            if let Some(&idx) = self.search_matches.get(cursor) {
                self.selected = Some(idx);
                self.scroll = idx.saturating_sub(self.viewport_rows / 2);
                self.clamp_scroll();
                self.auto_follow = false;
            }
        }
    }

    /// Returns the current search query, if any.
    pub fn search_query(&self) -> Option<&str> {
        self.search_query.as_deref()
    }

    pub fn search_matches(&self) -> &[usize] {
        &self.search_matches
    }

    /// Returns the current search cursor position (index into search_matches).
    pub fn search_cursor(&self) -> Option<usize> {
        self.search_cursor
    }

    /// Returns whether search mode is active.
    ///
    /// When search is active, the footer is replaced with a search input box
    /// showing the current query and match navigation hints.
    pub fn search_active(&self) -> bool {
        self.search_active
    }

    /// Activates search mode, saving the current scroll and selection position.
    ///
    /// Per the PRD (lines 317-324):
    /// - Temporarily replaces the status bar (footer) content with the search input box
    /// - When cancelled with Esc, restores the original viewport position
    pub fn enter_search_mode(&mut self) {
        if self.search_active {
            return; // Already in search mode
        }
        self.search_active = true;
        self.pre_search_scroll = Some(self.scroll);
        self.pre_search_selected = self.selected;
        // Initialize with empty query
        self.search_query = None;
        self.search_matches.clear();
        self.search_cursor = None;
    }

    /// Exits search mode and restores the original scroll/selection position.
    ///
    /// Called when the user presses Esc (dismiss-overlay) during search.
    /// Per the PRD: "exits incremental search mode and returns to viewport
    /// position before starting the search."
    pub fn cancel_search_mode(&mut self) {
        if !self.search_active {
            return;
        }
        self.search_active = false;
        // Restore scroll position
        if let Some(scroll) = self.pre_search_scroll.take() {
            self.scroll = scroll;
        }
        // Restore selection
        self.selected = self.pre_search_selected.take();
        // Clear search state
        self.search_query = None;
        self.search_matches.clear();
        self.search_cursor = None;
    }

    /// Exits search mode and keeps the current selection.
    ///
    /// Called when the user presses Enter (activate-current-item) during search.
    /// Per the PRD: "selects the current match and exits incremental search mode.
    /// The viewport stays at the selected match."
    pub fn confirm_search_mode(&mut self) {
        if !self.search_active {
            return;
        }
        self.search_active = false;
        // Don't restore position - keep the current selection and scroll
        self.pre_search_scroll = None;
        self.pre_search_selected = None;
        // Clear search state but keep selection
        self.search_query = None;
        self.search_matches.clear();
        self.search_cursor = None;
    }

    /// Appends a character to the search query.
    /// Used when typing in search mode.
    pub fn append_search_char(&mut self, ch: char) {
        let new_query = match &self.search_query {
            Some(q) => format!("{}{}", q, ch),
            None => ch.to_string(),
        };
        self.set_search_query(new_query);
    }

    /// Removes the last character from the search query (backspace).
    pub fn backspace_search(&mut self) {
        if let Some(ref q) = self.search_query {
            let mut chars: Vec<char> = q.chars().collect();
            chars.pop();
            if chars.is_empty() {
                self.search_query = None;
                self.search_matches.clear();
                self.search_cursor = None;
            } else {
                let new_query: String = chars.into_iter().collect();
                self.set_search_query(new_query);
            }
        }
    }

    /// Returns whether the given activity index is a search match.
    ///
    /// Used by the view layer to determine if a card should be highlighted.
    pub fn is_search_match(&self, index: usize) -> bool {
        self.search_active && self.search_matches.contains(&index)
    }

    /// Returns whether the given activity index is the current (focused) search match.
    ///
    /// The current match gets a brighter highlight to distinguish it from other matches.
    pub fn is_current_search_match(&self, index: usize) -> bool {
        if !self.search_active {
            return false;
        }
        if let Some(cursor) = self.search_cursor {
            if let Some(&match_idx) = self.search_matches.get(cursor) {
                return match_idx == index;
            }
        }
        false
    }

    pub fn output_modal(&self) -> Option<&OutputModal> {
        self.output_modal.as_ref()
    }

    pub fn open_output_modal<S1: Into<String>, S2: Into<String>>(
        &mut self,
        kind: OutputModalKind,
        title: S1,
        body: S2,
    ) {
        self.output_modal = Some(OutputModal {
            kind,
            title: title.into(),
            body: body.into(),
        });
    }

    pub fn close_modal(&mut self) {
        self.output_modal = None;
    }

    /// The active sudo approval dialog, if any.
    pub fn sudo_approval(
        &self,
    ) -> Option<&crate::view_model::sudo_approval_model::SudoApprovalViewModel> {
        self.sudo_approval.as_ref()
    }

    /// Set the session id this view is watching (required to open the Share
    /// popup — Session-Sharing M12).
    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
    }

    /// The session id this view is watching, if known.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The active Share popup, if open.
    pub fn share_modal(&self) -> Option<&crate::view_model::share_modal::ShareModalViewModel> {
        self.share_modal.as_ref()
    }

    /// Mutable access to the active Share popup (for the loop to apply mint /
    /// list / revoke results).
    pub fn share_modal_mut(
        &mut self,
    ) -> Option<&mut crate::view_model::share_modal::ShareModalViewModel> {
        self.share_modal.as_mut()
    }

    /// Open the Share popup for the current session (the `share-session`
    /// operation). No-op when the session id is unknown. `completed` collapses
    /// the mode segment to View only; `max_scope` is the operator scope ceiling.
    pub fn open_share(
        &mut self,
        completed: bool,
        max_scope: Option<ah_rest_api_contract::sharing::ShareScope>,
    ) {
        if let Some(session_id) = self.session_id.clone() {
            self.share_modal = Some(crate::view_model::share_modal::ShareModalViewModel::new(
                session_id, completed, max_scope,
            ));
        }
    }

    /// Close the Share popup.
    pub fn close_share(&mut self) {
        self.share_modal = None;
    }

    /// Feed a key into the active Share popup, returning the popup's intent
    /// (mint / revoke / refresh / close) for the loop to act on. A `Closed`
    /// intent dismisses the popup here. Returns `None` when no popup is active
    /// or the key produced only a local state change.
    pub fn handle_share_key(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<crate::view_model::share_modal::ShareModalIntent> {
        let modal = self.share_modal.as_mut()?;
        match modal.handle_key(key) {
            Some(crate::view_model::share_modal::ShareModalIntent::Closed) => {
                self.share_modal = None;
                Some(crate::view_model::share_modal::ShareModalIntent::Closed)
            }
            other => other,
        }
    }

    /// Raise the sudo approval dialog for an escalated [`SudoApprovalRequest`].
    ///
    /// The broker (running in-process via M3's `ArmedBroker`) blocks on its
    /// `PendingRegistry::decide` until a decision is posted back; the loop that
    /// surfaces the request calls this to render the dialog.
    pub fn open_sudo_approval(&mut self, request: ah_sudo_broker::SudoApprovalRequest) {
        self.sudo_approval =
            Some(crate::view_model::sudo_approval_model::SudoApprovalViewModel::new(request));
    }

    /// Feed a key into the active sudo approval dialog.
    ///
    /// Returns `Some((request_id, outcome))` once the user makes a final
    /// decision; the caller is responsible for posting it to the broker via
    /// `PendingRegistry::resolve(request_id, outcome)` and the dialog is then
    /// dismissed. Returns `None` while the dialog stays open (or when no dialog
    /// is active).
    pub fn handle_sudo_approval_key(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<(u64, ah_sudo_broker::ApprovalOutcome)> {
        let dialog = self.sudo_approval.as_mut()?;
        let id = dialog.request().id;
        if let Some(outcome) = dialog.handle_key(key) {
            self.sudo_approval = None;
            Some((id, outcome))
        } else {
            None
        }
    }

    /// The active egress-broker domain-approval dialog, if any (EG1).
    pub fn domain_approval(
        &self,
    ) -> Option<&crate::view_model::domain_approval_model::DomainApprovalViewModel> {
        self.domain_approval.as_ref()
    }

    /// Raise the domain-approval dialog for a pending [`DomainApprovalRequest`].
    ///
    /// The egress broker blocks on its `PendingRegistry::decide` until a decision
    /// is posted back; the loop that surfaces the request calls this to render the
    /// dialog.
    pub fn open_domain_approval(&mut self, request: ah_egress_broker::DomainApprovalRequest) {
        self.domain_approval =
            Some(crate::view_model::domain_approval_model::DomainApprovalViewModel::new(request));
    }

    /// Feed a key into the active domain-approval dialog.
    ///
    /// Returns `Some((request_id, outcome))` once the user makes a final decision;
    /// the caller posts it to the broker via `PendingRegistry::resolve` and the
    /// dialog is then dismissed. Returns `None` while it stays open (or when no
    /// dialog is active).
    pub fn handle_domain_approval_key(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<(u64, ah_egress_broker::ApprovalOutcome)> {
        let dialog = self.domain_approval.as_mut()?;
        let id = dialog.request().id;
        if let Some(outcome) = dialog.handle_key(key) {
            self.domain_approval = None;
            Some((id, outcome))
        } else {
            None
        }
    }

    // --- Inline AGENT QUESTION answering (Agent-Question-Automation M7) ---

    /// Index of the first unanswered blocking-question card in the timeline, if
    /// any. Used by the inbox/session-list VM and the loop to know a session is
    /// parked on a question (drives the blocked bucket / inbox-on-stop).
    pub fn first_unanswered_question(&self) -> Option<usize> {
        self.activity
            .iter()
            .position(|row| matches!(row, AgentActivityRow::AgentQuestion(q) if q.is_unanswered()))
    }

    /// Whether this session is currently parked on an unanswered blocking
    /// question (the inbox-on-stop signal). A session that stops/goes dormant in
    /// this state buckets into the Input-Required inbox **blocked** bucket.
    pub fn is_blocked_on_question(&self) -> bool {
        self.first_unanswered_question().is_some()
    }

    /// The index of the question card currently being answered in place, if any.
    pub fn answering(&self) -> Option<usize> {
        self.answering
    }

    /// Read-only access to the question row being answered (or the row at
    /// `index`), if it is an `AgentQuestion`.
    pub fn question_row_at(
        &self,
        index: usize,
    ) -> Option<&crate::view_model::task_execution::AgentQuestionRow> {
        match self.activity.get(index) {
            Some(AgentActivityRow::AgentQuestion(q)) => Some(q),
            _ => None,
        }
    }

    /// Begin answering the inline blocking-question card at `index` in place.
    ///
    /// Enters the question-answering minor mode: subsequent keys navigate/edit
    /// the answer instead of the timeline. No-op if `index` is not an unanswered
    /// question card. Returns `true` if answering started.
    pub fn begin_answering(&mut self, index: usize) -> bool {
        let is_open_question = matches!(
            self.activity.get(index),
            Some(AgentActivityRow::AgentQuestion(q)) if q.is_unanswered()
        );
        if is_open_question {
            self.answering = Some(index);
            self.selected = Some(index);
            self.auto_follow = false;
            true
        } else {
            false
        }
    }

    /// Convenience for the inbox path: begin answering the first unanswered
    /// blocking-question card in this session (inbox-on-stop → answer here).
    pub fn begin_answering_first_question(&mut self) -> bool {
        match self.first_unanswered_question() {
            Some(idx) => self.begin_answering(idx),
            None => false,
        }
    }

    /// Feed a key into the active question-answering minor mode.
    ///
    /// Choice kinds: Up/Down move the cursor, Space toggles a multi-choice
    /// selection, digits jump to an option, Enter submits. Free-form: printable
    /// characters / Backspace edit the buffer, Enter submits. Confirmation: `y`
    /// or `n` submits. Esc cancels answering (leaving the question unanswered).
    ///
    /// Returns `Some(AnswerQuestion { .. })` when the user submits (the row is
    /// marked answered and the loop delivers the answer via the reused answer
    /// channel), otherwise `None` while the card stays open.
    pub fn handle_question_key(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<AgentSessionMsg> {
        use ah_rest_api_contract::types::SessionAgentQuestionKind as Kind;
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};

        let index = self.answering?;
        let Some(AgentActivityRow::AgentQuestion(q)) = self.activity.get_mut(index) else {
            self.answering = None;
            return None;
        };

        // Escape cancels answering without delivering.
        if key.code == KeyCode::Esc {
            self.answering = None;
            return Some(AgentSessionMsg::RedrawRequested);
        }

        let mut submit: Option<String> = None;
        match q.kind {
            Kind::SingleChoice | Kind::MultiChoice => match key.code {
                KeyCode::Up => {
                    q.cursor = q.cursor.saturating_sub(1);
                }
                KeyCode::Down => {
                    if q.cursor + 1 < q.options.len() {
                        q.cursor += 1;
                    }
                }
                KeyCode::Char(' ') if matches!(q.kind, Kind::MultiChoice) => {
                    if let Some(pos) = q.selected.iter().position(|i| *i == q.cursor) {
                        q.selected.remove(pos);
                    } else {
                        q.selected.push(q.cursor);
                    }
                }
                KeyCode::Char(c) if c.is_ascii_digit() && c != '0' => {
                    let n = (c as u8 - b'1') as usize;
                    if n < q.options.len() {
                        q.cursor = n;
                        if matches!(q.kind, Kind::MultiChoice) {
                            if let Some(pos) = q.selected.iter().position(|i| *i == n) {
                                q.selected.remove(pos);
                            } else {
                                q.selected.push(n);
                            }
                        }
                    }
                }
                KeyCode::Enter => {
                    if matches!(q.kind, Kind::MultiChoice) {
                        let mut chosen = q.selected.clone();
                        if chosen.is_empty() {
                            chosen.push(q.cursor);
                        }
                        chosen.sort_unstable();
                        chosen.dedup();
                        let answer = chosen
                            .iter()
                            .filter_map(|i| q.options.get(*i))
                            .map(|o| o.label.clone())
                            .collect::<Vec<_>>()
                            .join(", ");
                        submit = Some(answer);
                    } else if let Some(opt) = q.options.get(q.cursor) {
                        q.selected = vec![q.cursor];
                        submit = Some(opt.label.clone());
                    }
                }
                _ => {}
            },
            Kind::FreeForm => match key.code {
                KeyCode::Backspace => {
                    q.text.pop();
                }
                KeyCode::Enter => {
                    submit = Some(q.text.clone());
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    q.text.push(c);
                }
                _ => {}
            },
            Kind::Confirmation => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => submit = Some("yes".to_string()),
                KeyCode::Char('n') | KeyCode::Char('N') => submit = Some("no".to_string()),
                KeyCode::Enter => submit = Some("yes".to_string()),
                _ => {}
            },
        }

        if let Some(answer) = submit {
            let request = q.request.clone();
            q.answer = Some(answer.clone());
            self.answering = None;
            return Some(AgentSessionMsg::AnswerQuestion { request, answer });
        }

        Some(AgentSessionMsg::RedrawRequested)
    }

    pub fn task_entry(&self) -> &TaskEntryViewModel {
        &self.task_entry
    }

    pub fn task_entry_mut(&mut self) -> &mut TaskEntryViewModel {
        &mut self.task_entry
    }

    pub fn handle_mouse_action(
        &mut self,
        action: AgentSessionMouseAction,
    ) -> Option<AgentSessionMsg> {
        use AgentSessionMouseAction::*;
        match action {
            Copy(idx) => {
                self.selected = Some(idx);
                self.focus = FocusArea::Control(ControlFocus::Copy);
                Some(AgentSessionMsg::ActivateControl {
                    index: idx,
                    action: ControlAction::Copy,
                })
            }
            Expand(idx) => {
                self.selected = Some(idx);
                self.focus = FocusArea::Control(ControlFocus::Expand);
                Some(AgentSessionMsg::ActivateControl {
                    index: idx,
                    action: ControlAction::Expand,
                })
            }
            Stop(idx) => {
                self.selected = Some(idx);
                self.focus = FocusArea::Control(ControlFocus::Stop);
                Some(AgentSessionMsg::ActivateControl {
                    index: idx,
                    action: ControlAction::Stop,
                })
            }
            ToggleCard(idx) => {
                self.selected = Some(idx);
                self.auto_follow = false;
                self.focus = FocusArea::Timeline;
                self.toggle_card(idx);
                Some(AgentSessionMsg::RedrawRequested)
            }
            ForkHere(idx) => {
                self.set_fork_index(Some(idx));
                self.show_fork_tooltip = true;
                Some(AgentSessionMsg::ForkAt(idx))
            }
            SwitchUi => Some(AgentSessionMsg::ToggleAgentActivityUi),
            OpenContextBreakdown => {
                self.context_sidebar_visible = true;
                // A click on `N% ctx` opens the sidebar: ask the endpoint
                // (LRC-AREQ4).
                self.usage.open_context();
                None
            }
            // `? All shortcuts` opens the help modal, as `?` does.
            ShowAllShortcuts => {
                self.show_shortcut_help = true;
                Some(AgentSessionMsg::RedrawRequested)
            }
            // The cost, account and halts popups, the contributed widgets'
            // actions, the inbox, New conversation, the leader and the
            // workspace tools belong to the switchable session, which takes
            // the click before the model sees it.
            OpenCostPopup
            | OpenAccountPopup
            | OpenHaltsPopup
            | ContributedWidget(_)
            | InboxNext
            | OpenInbox
            | NewConversation
            | EnterLeader
            | OpenWorkspaceTool(_)
            | OpenEventMark { .. } => None,
        }
    }

    /// Move selection up by delta positions.
    ///
    /// Implements off-screen re-entry behavior per PRD:
    /// > "If the currently selected card is outside the visible viewport, pressing navigate-up
    /// > selects the bottommost visible card."
    ///
    /// When selection is below the visible viewport, pressing Up will jump the selection
    /// to the bottommost visible card instead of moving by delta from the off-screen position.
    fn move_selection_up(&mut self, delta: usize) {
        if self.activity.is_empty() {
            return;
        }

        // In the rows the presentation shows (AFP): a collapsed group is one
        // stop, at its card; the scroll counts the same rows.
        let display = self.display_indices();
        if display.is_empty() {
            return;
        }
        let current = match self.selected {
            Some(selected) => Self::display_position(&display, selected),
            None => display.len() - 1,
        };
        let viewport_bottom = (self.scroll + self.viewport_rows).min(display.len());

        // Off-screen re-entry: if selection is below viewport, jump to bottommost visible
        let new = if current >= viewport_bottom {
            // Selection is below viewport - re-enter at bottom edge
            viewport_bottom.saturating_sub(1)
        } else {
            // Normal navigation: move up by delta
            current.saturating_sub(delta)
        };

        self.selected = Some(display[new]);

        // Adjust scroll if needed to keep selection visible
        if new < self.scroll {
            self.scroll = new;
            self.clamp_scroll();
        }
        self.auto_follow = false;
        // Update docking state when selection changes scroll position
        self.update_hero_dock_state();
    }

    /// Move selection down by delta positions.
    ///
    /// Implements off-screen re-entry behavior per PRD:
    /// > "If the currently selected card is outside the visible viewport, pressing navigate-down
    /// > selects the topmost visible card."
    ///
    /// When selection is above the visible viewport, pressing Down will jump the selection
    /// to the topmost visible card instead of moving by delta from the off-screen position.
    fn move_selection_down(&mut self, delta: usize) {
        if self.activity.is_empty() {
            return;
        }

        let display = self.display_indices();
        if display.is_empty() {
            return;
        }
        let max_idx = display.len() - 1;
        let current =
            self.selected.map_or(0, |selected| Self::display_position(&display, selected));

        // Off-screen re-entry: if selection is above viewport, jump to topmost visible
        let new = if current < self.scroll {
            // Selection is above viewport - re-enter at top edge
            self.scroll.min(max_idx)
        } else {
            // Normal navigation: move down by delta
            (current + delta).min(max_idx)
        };

        self.selected = Some(display[new]);

        // Adjust scroll if needed to keep selection visible
        let bottom = self.scroll + self.viewport_rows;
        if new >= bottom {
            self.scroll = new.saturating_sub(self.viewport_rows).saturating_add(1);
            self.clamp_scroll();
        }

        if new == max_idx {
            self.auto_follow = true;
        }
        // Update docking state when selection changes scroll position
        self.update_hero_dock_state();
    }

    /// Move fork index by delta positions.
    ///
    /// Implements off-screen re-entry behavior per PRD:
    /// > "If the Instructions Card is currently docked or positioned outside the visible viewport,
    /// > pressing move-to-next-snapshot moves it to the topmost visible insertion point,
    /// > and move-to-previous-snapshot moves it to the bottommost visible insertion point."
    fn move_fork_index(&mut self, delta: i32) {
        let len = self.activity.len();
        if len == 0 {
            return;
        }

        let current = self.fork_index.unwrap_or(0);
        let step = delta.unsigned_abs() as usize;
        let viewport_bottom = (self.scroll + self.viewport_rows).min(len);

        let new = if delta.is_negative() {
            // Moving up (previous snapshot)
            if current >= viewport_bottom {
                // Fork is below viewport - re-enter at bottom edge
                viewport_bottom.saturating_sub(1)
            } else {
                // Normal navigation
                current.saturating_sub(step.min(current))
            }
        } else {
            // Moving down (next snapshot)
            if current < self.scroll {
                // Fork is above viewport - re-enter at top edge
                self.scroll
            } else {
                // Normal navigation
                current.saturating_add(step).min(len.saturating_sub(1))
            }
        };

        self.fork_index = Some(new);
        self.show_fork_tooltip = true;
        self.auto_follow = false;
    }

    pub fn handle_key_with_minor_modes(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<AgentSessionMsg> {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};

        // The sudo approval dialog (M4) takes priority over all other input
        // while present: route every key into it. A final decision emits a
        // SudoDecision message for the loop to post back to the broker; until
        // then we just request a redraw.
        if self.sudo_approval.is_some() {
            return match self.handle_sudo_approval_key(key) {
                Some((id, outcome)) => Some(AgentSessionMsg::SudoDecision { id, outcome }),
                None => Some(AgentSessionMsg::RedrawRequested),
            };
        }

        // The domain-approval dialog (EG1) has the same highest-priority modal
        // treatment as the sudo dialog: while present, route every key into it. A
        // final decision emits a DomainDecision message for the loop to post back
        // to the egress broker; until then we just request a redraw. Only one of
        // the two approval dialogs is ever shown at a time (the auto-raise polls
        // cross-check both), so this ordering never drops a request.
        if self.domain_approval.is_some() {
            return match self.handle_domain_approval_key(key) {
                Some((id, outcome)) => Some(AgentSessionMsg::DomainDecision { id, outcome }),
                None => Some(AgentSessionMsg::RedrawRequested),
            };
        }

        // The Share popup (Session-Sharing M12) takes modal priority while open:
        // route every key into it. Selecting Copy / Manage / Revoke emits a
        // ShareIntent message the loop performs against the M6 endpoints; Close
        // dismisses the popup. Other keys adjust local selection → redraw.
        if self.share_modal.is_some() {
            return match self.handle_share_key(key) {
                Some(intent) => Some(AgentSessionMsg::ShareIntent(intent)),
                None => Some(AgentSessionMsg::RedrawRequested),
            };
        }

        // While answering an inline AGENT QUESTION card (Agent-Question-
        // Automation M7), route every key into the question-answering minor
        // mode. On submit this returns an AnswerQuestion message the loop
        // delivers through the reused answer channel; otherwise it edits the
        // in-place answer state (choice cursor / selection / free text).
        if self.answering.is_some() {
            return self.handle_question_key(key);
        }

        // The `?` shortcut-help modal (shared with the native SessionViewer).
        // While open, any key dismisses it. When closed, `?` opens it — but not
        // while typing into the task entry (Instructions focus, where `?` is a
        // literal character) nor during search (where `?` navigates backward).
        if self.show_shortcut_help {
            self.show_shortcut_help = false;
            return Some(AgentSessionMsg::RedrawRequested);
        }
        if matches!(key.code, KeyCode::Char('?'))
            && !self.search_active
            && self.focus != FocusArea::Instructions
        {
            self.show_shortcut_help = true;
            return Some(AgentSessionMsg::RedrawRequested);
        }

        // Handle search mode character input first
        // When search is active, typing adds characters to the search query
        // Exception: '/' and '?' are used for forward/backward navigation
        if self.search_active {
            match key.code {
                KeyCode::Char('/') | KeyCode::Char('?') => {
                    // Fall through to normal key handling for search navigation
                }
                KeyCode::Char(ch) => {
                    self.append_search_char(ch);
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                KeyCode::Backspace => {
                    self.backspace_search();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                _ => {
                    // Fall through to normal key handling for special keys
                }
            }
        }

        // On the timeline, `Space` opens or closes the selected card as
        // `Enter` does, and `y` copies it (AAT-AREQ1, AAT-AREQ2).
        if matches!(self.focus, FocusArea::Timeline | FocusArea::Control(_))
            && !self.search_active
            && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        {
            match key.code {
                KeyCode::Char(' ') => {
                    if let Some(idx) = self.selected {
                        self.auto_follow = false;
                        self.toggle_card(idx);
                        return Some(AgentSessionMsg::RedrawRequested);
                    }
                }
                KeyCode::Char('y') => {
                    if let Some(idx) = self.selected {
                        return Some(AgentSessionMsg::ActivateControl {
                            index: idx,
                            action: ControlAction::Copy,
                        });
                    }
                }
                _ => {}
            }
        }

        // Resolve via minor modes
        if let Some(operation) = self.resolve_operation(key) {
            return self.handle_operation(operation, key);
        }

        // Handle character input for the task entry textarea when focused on Instructions.
        // This mirrors the dashboard's handle_char_input() pattern.
        if self.focus == FocusArea::Instructions {
            if let KeyCode::Char(_) = key.code {
                // Forward the key event to the task entry's textarea
                self.task_entry.description.input(key);
                self.task_entry.on_content_changed();
                return Some(AgentSessionMsg::RedrawRequested);
            }
        }

        None
    }

    fn resolve_operation(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<KeyboardOperation> {
        self.input_state.update(&key);
        let processed = self.input_state.preprocess_key_event(key);
        let modes: Vec<&'static crate::view_model::input::InputMinorMode> = match self.focus {
            FocusArea::Instructions => vec![
                &minor_modes::TEXT_EDITING_PROMINENT_MODE,
                &minor_modes::TEXT_EDITING_MODE,
                &minor_modes::SEARCH_MODE,
                &ACTIVITY_NAV_MODE,
            ],
            FocusArea::Control(_) | FocusArea::Timeline => {
                vec![&minor_modes::SEARCH_MODE, &ACTIVITY_NAV_MODE]
            }
        };
        modes
            .into_iter()
            .find_map(|mode| mode.resolve_key_to_operation(&processed, &self.settings))
    }

    fn handle_operation(
        &mut self,
        op: KeyboardOperation,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<AgentSessionMsg> {
        match self.focus {
            FocusArea::Instructions => {
                let mut needs_redraw = false;
                let result = self.task_entry.handle_keyboard_operation(op, &key, &mut needs_redraw);
                match result {
                    crate::view_model::task_entry::KeyboardOperationResult::Handled => {
                        Some(AgentSessionMsg::RedrawRequested)
                    }
                    crate::view_model::task_entry::KeyboardOperationResult::NotHandled => {
                        // allow fallthrough for navigation ops
                        self.handle_operation_timeline(op)
                    }
                    crate::view_model::task_entry::KeyboardOperationResult::Bubble {
                        operation,
                    } => Some(AgentSessionMsg::TaskEntry(operation)),
                    crate::view_model::task_entry::KeyboardOperationResult::TaskLaunched {
                        ..
                    } => Some(AgentSessionMsg::TaskEntry(op)),
                }
            }
            _ => self.handle_operation_timeline(op),
        }
    }

    fn handle_operation_timeline(&mut self, op: KeyboardOperation) -> Option<AgentSessionMsg> {
        match op {
            KeyboardOperation::MoveToNextLine => {
                self.move_selection_down(1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToPreviousLine => {
                self.auto_follow = false;
                self.move_selection_up(1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToEndOfDocument => {
                self.scroll_to_end();
                if !self.activity.is_empty() {
                    self.selected = Some(self.activity.len() - 1);
                }
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToBeginningOfDocument => {
                self.scroll = 0;
                self.selected = Some(0);
                self.auto_follow = false;
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ScrollDownOneScreen => {
                self.scroll_down(self.screen_cards());
                self.move_selection_down(self.screen_cards());
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ScrollUpOneScreen => {
                self.auto_follow = false;
                self.scroll_up(self.screen_cards());
                self.move_selection_up(self.screen_cards());
                Some(AgentSessionMsg::RedrawRequested)
            }
            // The cards have no control box (AAT-AREQ1): `Tab` moves between
            // the timeline and the Instructions Card, when it is shown.
            KeyboardOperation::MoveToNextField | KeyboardOperation::MoveToPreviousField => {
                self.focus = match self.focus {
                    FocusArea::Timeline | FocusArea::Control(_) if self.show_task_entry => {
                        FocusArea::Instructions
                    }
                    _ => FocusArea::Timeline,
                };
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToNextSnapshot => {
                self.move_fork_index(1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::MoveToPreviousSnapshot => {
                self.move_fork_index(-1);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ActivateCurrentItem => {
                // When search is active, Enter confirms the search and keeps the selection
                if self.search_active {
                    self.confirm_search_mode();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                // A group's row expands or collapses the group (AFP-AREQ1).
                if let Some(idx) = self.selected {
                    if self.toggle_group_of(idx) {
                        return Some(AgentSessionMsg::RedrawRequested);
                    }
                }
                // Activating a selected, unanswered AGENT QUESTION card starts
                // answering it in place (Agent-Question-Automation M7).
                if let Some(idx) = self.selected {
                    if matches!(
                        self.activity.get(idx),
                        Some(AgentActivityRow::AgentQuestion(q)) if q.is_unanswered()
                    ) && self.begin_answering(idx)
                    {
                        return Some(AgentSessionMsg::RedrawRequested);
                    }
                }
                match self.focus {
                    // `Enter` on the selected card opens it in place, or
                    // closes it (AAT-AREQ2).
                    FocusArea::Control(_) | FocusArea::Timeline => {
                        if let Some(idx) = self.selected {
                            self.focus = FocusArea::Timeline;
                            self.auto_follow = false;
                            self.toggle_card(idx);
                        }
                        Some(AgentSessionMsg::RedrawRequested)
                    }
                    FocusArea::Instructions => Some(AgentSessionMsg::TaskEntry(
                        KeyboardOperation::ActivateCurrentItem,
                    )),
                }
            }
            KeyboardOperation::DismissOverlay => {
                if self.output_modal.is_some() {
                    self.close_modal();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                // When search is active, Esc cancels and restores original position
                if self.search_active {
                    self.cancel_search_mode();
                    return Some(AgentSessionMsg::RedrawRequested);
                }
                // `Escape` closes the selected card when it is open
                // (AAT-AREQ2), before it leaves the view.
                if let Some(idx) = self.selected {
                    if self.close_card(idx) || self.collapse_group_at(idx) {
                        return Some(AgentSessionMsg::RedrawRequested);
                    }
                }
                Some(AgentSessionMsg::QuitRequested)
            }
            KeyboardOperation::IncrementalSearchForward => {
                // If already in search mode, navigate to next match
                if self.search_active {
                    self.advance_search(SearchDirection::Forward);
                } else {
                    // Enter search mode
                    self.enter_search_mode();
                }
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::IncrementalSearchBackward => {
                // If already in search mode, navigate to previous match
                if self.search_active {
                    self.advance_search(SearchDirection::Backward);
                } else {
                    // Enter search mode
                    self.enter_search_mode();
                }
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::FindNext => {
                self.advance_search(SearchDirection::Forward);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::FindPrevious => {
                self.advance_search(SearchDirection::Backward);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::FocusDashboard => {
                // F1 — return to the dashboard grid view. Same effect as
                // DismissOverlay/Escape when no modal or search is active.
                Some(AgentSessionMsg::QuitRequested)
            }
            KeyboardOperation::ToggleContextSidebar => {
                self.toggle_context_sidebar();
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::CycleVerbosity => {
                self.cycle_verbosity();
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ShareSession => {
                // Open the Share popup for this session (Session-Sharing M12).
                // The completed flag / operator scope ceiling are not known to
                // this model yet (no live REST capabilities read), so open with
                // the conservative defaults; the popup gates scopes it is told
                // about and always offers the narrowest first.
                self.open_share(false, None);
                Some(AgentSessionMsg::RedrawRequested)
            }
            KeyboardOperation::ToggleAgentActivityUi => {
                // Runtime UI switch (M2): the switchable session loop reacts to
                // this message and flips the active view. The model state is
                // preserved so the timeline is intact when it becomes visible
                // again.
                Some(AgentSessionMsg::ToggleAgentActivityUi)
            }
            _ => None,
        }
    }

    /// Resolve a key event to a keyboard operation through this model's
    /// minor-mode tables without applying any side effects on the timeline
    /// (Session-Viewer-UI-Extensions M2). Used by the runtime UI-switch loop to
    /// detect the `ToggleAgentActivityUi` operation while the Agent Activity UI
    /// is the active view.
    pub fn resolve_minor_mode_operation(
        &mut self,
        key: ratatui::crossterm::event::KeyEvent,
    ) -> Option<KeyboardOperation> {
        self.resolve_operation(key)
    }

    fn row_text(row: &AgentActivityRow) -> String {
        match row {
            AgentActivityRow::AgentThought { thought } => thought.clone(),
            AgentActivityRow::ToolUse {
                tool_name,
                last_line,
                ..
            } => format!("{tool_name} {}", last_line.as_deref().unwrap_or("")),
            AgentActivityRow::AgentEdit {
                file_path,
                description,
                ..
            } => format!("edit {file_path} {}", description.as_deref().unwrap_or("")),
            AgentActivityRow::AgentRead { file_path, range } => {
                format!("read {file_path} {}", range.as_deref().unwrap_or(""))
            }
            AgentActivityRow::AgentDeleted { file_path, .. } => format!("deleted {file_path}"),
            AgentActivityRow::UserInput {
                author, content, ..
            } => format!("{author}: {content}"),
            AgentActivityRow::Plan {
                entries, is_update, ..
            } => {
                let status_text = if *is_update { "Plan updated" } else { "Plan" };
                let entries_summary: String =
                    entries.iter().map(|e| e.content.as_str()).collect::<Vec<_>>().join(", ");
                format!("{status_text}: {entries_summary}")
            }
            AgentActivityRow::AgentQuestion(q) => {
                let opts =
                    q.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>().join(", ");
                format!("AGENT QUESTION: {} {opts}", q.prompt)
            }
        }
    }

    fn compute_matches(&self) -> Vec<usize> {
        let query = match self.search_query.as_ref() {
            Some(q) if !q.is_empty() => q.to_lowercase(),
            _ => return Vec::new(),
        };
        self.activity
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let hay = Self::row_text(row).to_lowercase();
                if hay.contains(&query) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }

    fn advance_search(&mut self, direction: SearchDirection) {
        if self.search_matches.is_empty() {
            self.search_matches = self.compute_matches();
        }
        if self.search_matches.is_empty() {
            self.search_cursor = None;
            return;
        }
        let len = self.search_matches.len();
        let current = self.search_cursor.unwrap_or(0);
        let next = match direction {
            SearchDirection::Forward => (current + 1) % len,
            SearchDirection::Backward => current.checked_sub(1).unwrap_or(len - 1),
        };
        self.search_cursor = Some(next);
        let idx = self.search_matches[next];
        self.selected = Some(idx);
        self.scroll = idx.saturating_sub(self.viewport_rows / 2);
        self.clamp_scroll();
        self.auto_follow = false;
    }
}

#[derive(Clone, Copy)]
enum SearchDirection {
    Forward,
    Backward,
}

fn build_task_entry(
    autocomplete: Option<std::sync::Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: &crate::theme::Theme,
) -> TaskEntryViewModel {
    use crate::view_model::session_viewer_model::SessionViewerViewModel;
    let deps = autocomplete.unwrap_or_else(crate::viewer::default_autocomplete_dependencies);
    SessionViewerViewModel::build_task_entry_view_model(&deps, "agent-activity", None, theme)
}

/// The user's `ui.activity.verbosity` from the environment layer
/// (`AH_UI_ACTIVITY_VERBOSITY`, 0–3), else the table's default (AFP-AREQ4).
fn initial_verbosity() -> u8 {
    let count = crate::view_model::activity_presentation::level_count();
    std::env::var("AH_UI_ACTIVITY_VERBOSITY")
        .ok()
        .and_then(|value| value.trim().parse::<u8>().ok())
        .filter(|level| *level < count)
        .unwrap_or_else(crate::view_model::activity_presentation::default_verbosity)
}

#[cfg(test)]
mod agent_question_tests {
    //! Inline AGENT QUESTION card view-model tests (Agent-Question-Automation
    //! M7): a blocking `agentQuestion` renders as an inline activity card,
    //! answering it in place produces the answer delivery through the reused
    //! answer path (an `AnswerQuestion` message), and the row transitions to
    //! answered / the session unblocks.

    use super::*;
    use ah_rest_api_contract::types::{SessionAgentQuestionKind, SessionAgentQuestionOption};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn vm() -> AgentSessionViewModel {
        AgentSessionViewModel::new(
            "q-session".to_string(),
            Vec::new(),
            10,
            Settings::default(),
            None,
            crate::theme::Theme::default(),
        )
    }

    fn opt(label: &str) -> SessionAgentQuestionOption {
        SessionAgentQuestionOption {
            label: label.to_string(),
            ..Default::default()
        }
    }

    fn question_event(
        request: &str,
        kind: SessionAgentQuestionKind,
        prompt: &str,
        options: Vec<SessionAgentQuestionOption>,
    ) -> SessionEvent {
        SessionEvent::AgentQuestion {
            request: request.to_string(),
            kind,
            prompt: prompt.to_string(),
            options,
            ts: chrono::Utc::now(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// The load-bearing M7 verification (view-model half): a blocking
    /// `agentQuestion` becomes an inline AGENT QUESTION activity card; answering
    /// it in place emits the answer through the reused delivery path and the row
    /// transitions to answered.
    #[test]
    fn e2e_tui_inline_question_card_answers_and_unblocks() {
        let mut model = vm();

        // A blocking single-choice question parks the session.
        model.handle_session_event(&question_event(
            "req-1",
            SessionAgentQuestionKind::SingleChoice,
            "Which auth method?",
            vec![opt("OAuth"), opt("API key"), opt("Device code")],
        ));

        // It renders as exactly one inline AgentQuestion card, unanswered, and
        // the session is recognized as blocked on a question.
        let idx = model.first_unanswered_question().expect("question card present and unanswered");
        assert!(model.is_blocked_on_question());
        let q = model.question_row_at(idx).expect("question row");
        assert_eq!(q.request, "req-1");
        assert_eq!(q.kind, SessionAgentQuestionKind::SingleChoice);
        assert_eq!(q.prompt, "Which auth method?");
        assert_eq!(q.options.len(), 3);
        assert!(q.is_unanswered());

        // Answer it in place: begin answering, move the cursor to "API key",
        // and submit. Submitting delivers the answer through the reused answer
        // path (an AnswerQuestion message) and marks the row answered.
        assert!(model.begin_answering(idx));
        assert_eq!(model.answering(), Some(idx));
        assert!(model.handle_question_key(key(KeyCode::Down)).is_some());
        let msg = model
            .handle_question_key(key(KeyCode::Enter))
            .expect("submit produces a message");
        match msg {
            AgentSessionMsg::AnswerQuestion { request, answer } => {
                assert_eq!(request, "req-1");
                assert_eq!(answer, "API key");
            }
            other => panic!("expected AnswerQuestion, got {other:?}"),
        }

        // The row transitions to answered and the session is no longer blocked.
        let q = model.question_row_at(idx).expect("question row");
        assert_eq!(q.answer.as_deref(), Some("API key"));
        assert!(!q.is_unanswered());
        assert!(!model.is_blocked_on_question());
        assert_eq!(model.answering(), None);
    }

    /// Free-form questions accept typed text and submit the buffer.
    #[test]
    fn free_form_question_delivers_typed_text() {
        let mut model = vm();
        model.handle_session_event(&question_event(
            "req-free",
            SessionAgentQuestionKind::FreeForm,
            "Name the branch?",
            Vec::new(),
        ));
        let idx = model.first_unanswered_question().expect("question");
        assert!(model.begin_answering(idx));
        for ch in "feat/x".chars() {
            assert!(model.handle_question_key(key(KeyCode::Char(ch))).is_some());
        }
        let msg = model.handle_question_key(key(KeyCode::Enter)).expect("submit");
        assert!(matches!(
            msg,
            AgentSessionMsg::AnswerQuestion { request, answer }
                if request == "req-free" && answer == "feat/x"
        ));
    }

    /// Confirmation questions submit yes/no on `y`/`n`.
    #[test]
    fn confirmation_question_delivers_yes_no() {
        let mut model = vm();
        model.handle_session_event(&question_event(
            "req-confirm",
            SessionAgentQuestionKind::Confirmation,
            "Proceed?",
            Vec::new(),
        ));
        let idx = model.first_unanswered_question().expect("question");
        assert!(model.begin_answering(idx));
        let msg = model.handle_question_key(key(KeyCode::Char('n'))).expect("submit");
        assert!(matches!(
            msg,
            AgentSessionMsg::AnswerQuestion { answer, .. } if answer == "no"
        ));
    }

    /// Multi-choice questions submit the space-selected labels.
    #[test]
    fn multi_choice_question_delivers_selected_labels() {
        let mut model = vm();
        model.handle_session_event(&question_event(
            "req-multi",
            SessionAgentQuestionKind::MultiChoice,
            "Pick features",
            vec![opt("A"), opt("B"), opt("C")],
        ));
        let idx = model.first_unanswered_question().expect("question");
        assert!(model.begin_answering(idx));
        // Select option 1 (A) at the cursor, move to option 3 (C), select it.
        assert!(model.handle_question_key(key(KeyCode::Char(' '))).is_some());
        assert!(model.handle_question_key(key(KeyCode::Down)).is_some());
        assert!(model.handle_question_key(key(KeyCode::Down)).is_some());
        assert!(model.handle_question_key(key(KeyCode::Char(' '))).is_some());
        let msg = model.handle_question_key(key(KeyCode::Enter)).expect("submit");
        assert!(matches!(
            msg,
            AgentSessionMsg::AnswerQuestion { answer, .. } if answer == "A, C"
        ));
    }

    /// Esc cancels answering without delivering; the question stays unanswered
    /// (still blocking), so it remains in the inbox-on-stop signal.
    #[test]
    fn esc_cancels_answering_without_delivering() {
        let mut model = vm();
        model.handle_session_event(&question_event(
            "req-esc",
            SessionAgentQuestionKind::SingleChoice,
            "Pick one",
            vec![opt("X"), opt("Y")],
        ));
        let idx = model.first_unanswered_question().expect("question");
        assert!(model.begin_answering(idx));
        let msg = model.handle_question_key(key(KeyCode::Esc)).expect("redraw");
        assert!(matches!(msg, AgentSessionMsg::RedrawRequested));
        assert_eq!(model.answering(), None);
        assert!(model.is_blocked_on_question());
        assert!(model.question_row_at(idx).unwrap().is_unanswered());
    }

    /// Re-emitting the same question request updates the existing card in place
    /// (idempotent per request id), e.g. on resume-from-dormant.
    #[test]
    fn re_emitted_question_is_idempotent() {
        let mut model = vm();
        let ev = question_event(
            "req-dup",
            SessionAgentQuestionKind::Confirmation,
            "Proceed?",
            Vec::new(),
        );
        model.handle_session_event(&ev);
        model.handle_session_event(&ev);
        let count = model
            .activity()
            .iter()
            .filter(|r| matches!(r, AgentActivityRow::AgentQuestion(_)))
            .count();
        assert_eq!(count, 1, "duplicate park does not stack question cards");
    }
}

#[cfg(test)]
mod presentation_navigation_tests {
    //! The scroll and the card selection count the rows the presentation shows
    //! (specs/Activity-Feed-Presentation.md): a collapsed group is one row and
    //! one stop, as `visible_indices` draws it.

    use super::*;
    use crate::view_model::task_execution::AgentActivityRow;

    fn read(path: &str) -> AgentActivityRow {
        AgentActivityRow::AgentRead {
            file_path: path.into(),
            range: None,
        }
    }

    fn thought(text: &str) -> AgentActivityRow {
        AgentActivityRow::AgentThought {
            thought: text.into(),
        }
    }

    /// A message, 20 reads, a message, 20 reads, a message: at the default
    /// level five rows (the reads are two groups).
    fn vm() -> AgentSessionViewModel {
        let mut rows = vec![thought("start")];
        rows.extend((0..20).map(|i| read(&format!("a{i}.rs"))));
        rows.push(thought("middle"));
        rows.extend((0..20).map(|i| read(&format!("b{i}.rs"))));
        rows.push(thought("end"));
        let mut model = AgentSessionViewModel::new(
            "s".to_string(),
            rows,
            3,
            Settings::default(),
            None,
            crate::theme::Theme::default(),
        );
        model.verbosity = 1;
        model
    }

    #[test]
    fn afp_the_scroll_counts_the_shown_rows() {
        let mut model = vm();
        assert_eq!(model.display_indices(), vec![0, 1, 21, 22, 42]);
        model.scroll_to_end();
        assert_eq!(model.visible_indices(), vec![21, 22, 42]);
        // One step up moves the view at once: no dead keys for the folded rows.
        model.scroll_up(1);
        assert_eq!(model.visible_indices(), vec![1, 21, 22]);
        model.scroll_down(1);
        assert_eq!(model.visible_indices(), vec![21, 22, 42]);
        assert!(model.auto_follow);
    }

    #[test]
    fn afp_card_selection_steps_over_a_collapsed_group_as_one_card() {
        let mut model = vm();
        model.scroll_to_end();
        model.select_card(42);
        // The group of the second 20 reads is one stop, at its card.
        model.move_selection_up(1);
        assert_eq!(model.selected, Some(22));
        model.move_selection_up(1);
        assert_eq!(model.selected, Some(21));
        // The first group's card, scrolled into view by one shown row.
        model.move_selection_up(1);
        assert_eq!(model.selected, Some(1));
        assert_eq!(model.visible_indices(), vec![1, 21, 22]);
        model.move_selection_down(3);
        assert_eq!(model.selected, Some(42));
        assert_eq!(model.visible_indices(), vec![21, 22, 42]);
    }
}

/// A tool's output as its card shows it: without the framing an agent puts
/// around a command's output (Codex's `Chunk ID:` … `Output:` header), and at
/// most 400 lines.
/// What a tool's card shows of its input before its output, as the native
/// clients show it (AAT-AREQ4): a written file's lines, numbered (Claude
/// Code's `Write`); an edit's removed and added text (`Edit`); a sub-agent's
/// whole task (Claude Code's `Task`, Codex's `spawn_agent`).
pub fn tool_input_preview(tool_name: &str, args: &serde_json::Value) -> Option<String> {
    let text = |key: &str| args.get(key).and_then(|v| v.as_str()).filter(|t| !t.trim().is_empty());
    match tool_name {
        "Write" => text("content").map(|content| {
            content
                .lines()
                .enumerate()
                .map(|(i, line)| format!("{}\t{line}", i + 1))
                .collect::<Vec<_>>()
                .join("\n")
        }),
        "Edit" => {
            let old = text("old_string").unwrap_or_default();
            let new = text("new_string")?;
            let mut lines: Vec<String> = old.lines().map(|line| format!("- {line}")).collect();
            lines.extend(new.lines().map(|line| format!("+ {line}")));
            Some(lines.join("\n"))
        }
        "Task" | "Agent" => text("prompt").map(|prompt| prompt.trim_end().to_string()),
        "spawn_agent" => text("message").map(|message| message.trim_end().to_string()),
        _ => None,
    }
}

/// A tool's output as its card shows it: [`tool_output_body`], except that
/// the recorder's own `protocol tool result accepted for snapshot`
/// acknowledgement is no output, and a Codex `spawn_agent`'s JSON reply reads
/// as Codex shows it, `Spawned <id> (<nickname>)`.
pub fn tool_output_display(tool_name: &str, output: &str) -> String {
    if output.trim() == "protocol tool result accepted for snapshot" {
        return String::new();
    }
    if tool_name == "spawn_agent" {
        if let Ok(reply) = serde_json::from_str::<serde_json::Value>(output.trim()) {
            if let Some(id) = reply.get("agent_id").and_then(|v| v.as_str()) {
                return match reply.get("nickname").and_then(|v| v.as_str()) {
                    Some(nickname) => format!("Spawned {id} ({nickname})"),
                    None => format!("Spawned {id}"),
                };
            }
        }
    }
    tool_output_body(output)
}

pub fn tool_output_body(output: &str) -> String {
    const MAX_LINES: usize = 400;
    let lines: Vec<&str> = output.lines().collect();
    let framed = lines.first().is_some_and(|first| first.trim_start().starts_with("Chunk ID:"));
    let start = if framed {
        lines.iter().position(|line| line.trim() == "Output:").map_or(0, |at| at + 1)
    } else {
        0
    };
    lines[start.min(lines.len())..]
        .iter()
        .take(MAX_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}
