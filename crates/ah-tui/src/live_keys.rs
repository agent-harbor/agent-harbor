// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder's Agent Harbor commands: the leader key, the command
//! palette and the inbox keys of its native view
//! (`specs/ah-agent-record.md` §6.0.5, LRK-AREQ1..7).
//!
//! In the live recorder's native view every key is the agent's; Agent
//! Harbor's commands are reached as `keys:ah-leader` followed by the
//! command's mnemonic follower (`h` the palette, `c` the context breakdown,
//! `$` the session cost, `v` the Agent Harbor versions, `Tab` the switch to
//! the AH TUI, `t`, `g` and `e` the workspace tools) or its own key (`F10`).
//! [`LIVE_RECORDER_COMMANDS`] is the one table of those commands, and
//! [`WORKSPACE_TOOL_COMMANDS`] adds the workspace tools of the session TUI
//! (`specs/TUI-PRD.md` § Task Window and Workspace Tools, TWT-AREQ2): the
//! command palette lists them ([`session_palette_entries`]), the leader-mode
//! status row names their prominent members ([`leader_followers`]) and the
//! follower resolution walks them (`SwitchableSession::handle_live_key`).
//! The key routing itself lives on
//! `SwitchableSession`, which owns both views; this module holds the
//! terminal-agnostic data and the palette model.

use crate::settings::{KeyMatcher, KeyboardOperation, KeymapConfig};
use crate::workspace_tools::WorkspaceTool;

/// One step through the inbox (`keys:inbox-next` / `keys:inbox-prev`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxStep {
    Next,
    Prev,
}

impl InboxStep {
    /// The keymap operation that takes this step.
    pub fn operation(self) -> KeyboardOperation {
        match self {
            InboxStep::Next => KeyboardOperation::InboxNext,
            InboxStep::Prev => KeyboardOperation::InboxPrev,
        }
    }
}

/// One item of the inbox list the bell opens (operator decision of
/// 2026-11-21: "TUI inbox bell opens an inbox list"): what waits on the
/// operator, in the source's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxListItem {
    /// What the item asks for: `Question`, `Approval`, `Feedback`, …
    pub kind: String,
    /// The waiting session's title (or its name, or its id).
    pub title: String,
}

/// The inbox order the viewer navigates (the server's inbox of
/// `specs/Inbox-Prioritization.md`). While one is attached to the live
/// recorder `Alt+]`/`Alt+[` need no leader and the status row shows the
/// `‹ N ›` segment (LRK-AREQ7). Nothing attaches one in production yet:
/// `ah inbox` is still Proposed.
pub trait InboxSource: Send {
    /// The number of items in the inbox: the `N` of `🔔 N`.
    fn count(&self) -> usize;
    /// Take one step through the inbox and show the item's session in this
    /// window (`specs/Agent-Activity-TUI-PRD.md` § "What Next does to the
    /// screen", step 2).
    fn step(&mut self, step: InboxStep);
    /// The session the next `step` lands on, with where its own pane is as
    /// far as the source knows, so that a pane showing it can be brought to
    /// the front instead; `None` when the source cannot say (the step then
    /// shows the item here).
    fn target(&self, _step: InboxStep) -> Option<crate::external_focus::NavigationTarget> {
        None
    }
    /// Take one step through the inbox without showing the item here: its
    /// own pane was brought to the front (the 2026-11-19 amendment: the
    /// window keeps its session).
    fn advance(&mut self, step: InboxStep) {
        let _ = step;
    }
    /// The items of the inbox, in its order: the rows of the list the bell
    /// opens (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ14, operator
    /// decision Q1 of 2026-11-21). The default lists none.
    fn items(&self) -> Vec<InboxListItem> {
        Vec::new()
    }
    /// Show the `index`-th item's session in this window (Enter on the
    /// list's row); the next step continues from it.
    fn show(&mut self, index: usize) {
        let _ = index;
    }
    /// The session of the `index`-th item, with where its own pane is, so
    /// that a pane showing it can be brought to the front instead; `None`
    /// when the source cannot say.
    fn item_target(&self, _index: usize) -> Option<crate::external_focus::NavigationTarget> {
        None
    }
    /// Make the `index`-th item the current one without showing it here: its
    /// own pane was brought to the front.
    fn select(&mut self, index: usize) {
        let _ = index;
    }
}

/// One Agent Harbor command of the live recorder.
#[derive(Debug, Clone, Copy)]
pub struct LiveCommand {
    pub operation: KeyboardOperation,
    /// The command's mnemonic follower (LRK-AREQ3): a binding resolved after
    /// the leader only (`c` for the context breakdown, `$` for the cost
    /// popup, `Tab` for the switch to the AH TUI), which acts the same over
    /// either view and is the key the palette and the leader-mode row name.
    /// It is the command's own operation when the command has no bare key
    /// anywhere, and a separate operation when it does (`Tab` for `F4`).
    pub mnemonic: Option<KeyboardOperation>,
}

const fn command(operation: KeyboardOperation) -> LiveCommand {
    LiveCommand {
        operation,
        mnemonic: None,
    }
}

const fn mnemonic(operation: KeyboardOperation, follower: KeyboardOperation) -> LiveCommand {
    LiveCommand {
        operation,
        mnemonic: Some(follower),
    }
}

/// Every Agent Harbor command the live recorder offers behind the leader, in
/// palette order: every command the session viewer's native view bound to a
/// bare key before §6.0.5, except the ones that stayed the agent's (the
/// arrows, `Tab`, `Enter`: `AGENT_PTY_PASSTHROUGH_OPERATIONS`) and `Esc`,
/// which cancels leader mode; and the popups of the status row: the context
/// breakdown (`keys:show-context-breakdown`, `c`,
/// `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3) and the session cost
/// (`keys:show-cost-breakdown`, `$`, SVSB-AREQ6) with its checkbox; the
/// account popup the runway segment opens (`keys:show-account-popup`, `a`,
/// SVSB-AREQ7), offered while the session has a hub to read the account from
/// ([`LiveCommandAvailability::account_popup`]); and the version popup the
/// leader-mode row's version item opens
/// (`keys:show-version-popup`, `v`, SVSB-AREQ12). A
/// follower is resolved against this table only, so a command missing here
/// is unreachable in the live recorder.
///
/// The follower resolution takes the first command whose key matches, and a
/// cursor-key binding also matches with Shift, so the snapshot navigation
/// (`Ctrl+Shift+Up/Down`) comes before the three-line scrolls (`Ctrl+Up/Down`);
/// a letter binding matches either case, so the recorded-changes modal
/// (`Ctrl+Shift+S`) comes before the search (`Ctrl+S`).
pub const LIVE_RECORDER_COMMANDS: &[LiveCommand] = &[
    mnemonic(
        KeyboardOperation::ToggleAgentActivityUi,
        KeyboardOperation::SwitchToAhTui,
    ),
    command(KeyboardOperation::CloseSessionToDashboard),
    command(KeyboardOperation::FocusDashboard),
    command(KeyboardOperation::OpenViewSwitcher),
    command(KeyboardOperation::ScrollUpOneScreen),
    command(KeyboardOperation::ScrollDownOneScreen),
    command(KeyboardOperation::MoveToBeginningOfDocument),
    command(KeyboardOperation::MoveToEndOfDocument),
    command(KeyboardOperation::ShowRecordedChanges),
    command(KeyboardOperation::IncrementalSearchForward),
    command(KeyboardOperation::MoveToPreviousSnapshot),
    command(KeyboardOperation::MoveToNextSnapshot),
    command(KeyboardOperation::ScrollUpThreeLines),
    command(KeyboardOperation::ScrollDownThreeLines),
    command(KeyboardOperation::NewConversation),
    command(KeyboardOperation::ShowExecutionFollower),
    mnemonic(
        KeyboardOperation::ShowContextBreakdown,
        KeyboardOperation::ShowContextBreakdown,
    ),
    mnemonic(
        KeyboardOperation::ShowCostBreakdown,
        KeyboardOperation::ShowCostBreakdown,
    ),
    command(KeyboardOperation::ToggleRealCost),
    mnemonic(
        KeyboardOperation::ShowAccountPopup,
        KeyboardOperation::ShowAccountPopup,
    ),
    mnemonic(
        KeyboardOperation::ShowVersionPopup,
        KeyboardOperation::ShowVersionPopup,
    ),
];

/// The workspace tools' commands (`specs/TUI-PRD.md` § Task Window and
/// Workspace Tools, TWT-AREQ2), in palette order: each tool's open-or-focus
/// command, a mnemonic follower of the leader (`t`, `g`, `e`), then each
/// tool's "Open another …", which has no default key. They are the session
/// TUI's, which has a [`crate::workspace_tools::WorkspaceTools`] port to run
/// them; a viewer without one (`ah session attach`, whose palette is
/// [`attach_palette_entries`]) neither lists nor resolves them.
pub const WORKSPACE_TOOL_COMMANDS: &[LiveCommand] = &[
    mnemonic(
        KeyboardOperation::OpenWorkspaceTerminal,
        KeyboardOperation::OpenWorkspaceTerminal,
    ),
    mnemonic(
        KeyboardOperation::OpenWorkspaceChanges,
        KeyboardOperation::OpenWorkspaceChanges,
    ),
    mnemonic(
        KeyboardOperation::OpenWorkspaceEditor,
        KeyboardOperation::OpenWorkspaceEditor,
    ),
    command(KeyboardOperation::OpenNewWorkspaceTerminal),
    command(KeyboardOperation::OpenNewWorkspaceChanges),
    command(KeyboardOperation::OpenNewWorkspaceEditor),
];

/// Every command of the session TUI's live recorder: [`LIVE_RECORDER_COMMANDS`]
/// then [`WORKSPACE_TOOL_COMMANDS`], the order the follower resolution and
/// the session palette walk them in.
pub fn session_commands() -> impl Iterator<Item = &'static LiveCommand> {
    LIVE_RECORDER_COMMANDS.iter().chain(WORKSPACE_TOOL_COMMANDS.iter())
}

/// One item of the leader-mode status row (LRK-AREQ5): a command, named by
/// its follower key ([`command_key_label`]) and a short label.
#[derive(Debug, Clone, Copy)]
struct LeaderRowItem {
    operation: KeyboardOperation,
    /// What the row says after the key (`Switch to AH TUI`).
    label: &'static str,
    /// A second command shown under the same label, its key joined with `/`
    /// (`PgUp/PgDn Scroll`).
    paired_with: Option<KeyboardOperation>,
}

/// The leader-mode status row's commands, in display order, after
/// `h All commands` and before `Esc Cancel`
/// (`specs/Session-Viewer-Status-Bar.md` § Leader mode): the mnemonic
/// followers first, then the most used keys.
const LEADER_ROW: &[LeaderRowItem] = &[
    LeaderRowItem {
        operation: KeyboardOperation::ToggleAgentActivityUi,
        label: "Switch to AH TUI",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::ShowContextBreakdown,
        label: "Context",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::ShowCostBreakdown,
        label: "Cost",
        paired_with: None,
    },
    // Listed only while the account popup is offered
    // ([`leader_followers_offering`]).
    LeaderRowItem {
        operation: KeyboardOperation::ShowAccountPopup,
        label: "Account",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::CloseSessionToDashboard,
        label: "Close session",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::OpenViewSwitcher,
        label: "Views",
        paired_with: None,
    },
    // The workspace tools, each listed only while it is configured
    // ([`leader_followers_offering`]).
    LeaderRowItem {
        operation: KeyboardOperation::OpenWorkspaceTerminal,
        label: "Shell",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::OpenWorkspaceChanges,
        label: "Changes",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::OpenWorkspaceEditor,
        label: "Editor",
        paired_with: None,
    },
    LeaderRowItem {
        operation: KeyboardOperation::ScrollUpOneScreen,
        label: "Scroll",
        paired_with: Some(KeyboardOperation::ScrollDownOneScreen),
    },
];

/// The inbox commands, offered without the leader while an inbox source is
/// attached (LRK-AREQ7).
pub const INBOX_STEPS: [InboxStep; 2] = [InboxStep::Next, InboxStep::Prev];

/// How a key is written in the live recorder's hints: the keymap's form, with
/// the page keys shortened as the status row spells them (`PgUp`, `PgDn`).
pub fn key_label(matcher: &KeyMatcher) -> String {
    match matcher.to_string().as_str() {
        "PageUp" => "PgUp".to_string(),
        "PageDown" => "PgDn".to_string(),
        other => other.to_string(),
    }
}

/// The label of the primary key bound to `operation`, honouring overrides;
/// `None` when it has no binding.
pub fn primary_key_label(keymap: &KeymapConfig, operation: KeyboardOperation) -> Option<String> {
    keymap.get_matchers(operation).first().map(key_label)
}

/// The key that reaches `operation` after the leader, as the palette and the
/// leader-mode row name it: its mnemonic follower when it has a bound one
/// (`Tab` for the switch to the AH TUI), otherwise its own key (`F10`).
pub fn command_key_label(keymap: &KeymapConfig, operation: KeyboardOperation) -> Option<String> {
    session_commands()
        .find(|cmd| cmd.operation == operation)
        .and_then(|cmd| cmd.mnemonic)
        .and_then(|follower| primary_key_label(keymap, follower))
        .or_else(|| primary_key_label(keymap, operation))
}

/// Which form of the leader the operator types in this host, and so how the
/// status row and the palette name it (`specs/ah-agent-record.md` §6.0.5
/// LRK-AREQ2). The leader is 0x1E, typed `Ctrl+6`; a few hosts take `Ctrl+6`
/// for themselves, and there `Ctrl+Shift+6` delivers 0x1E instead. The
/// keymap accepts both forms everywhere; only the name differs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LeaderForm {
    /// `Ctrl+6`.
    #[default]
    Plain,
    /// `Ctrl+Shift+6`: Terminal.app (it beeps on `Ctrl+6`), Zed, and the VS
    /// Code and Cursor terminal on Linux and Windows (which bind `Ctrl+6` to
    /// `workbench.action.focusSixthEditorGroup` and keep it from the shell).
    Shifted,
}

impl LeaderForm {
    /// The form for a host whose terminal sets `TERM_PROGRAM` to
    /// `term_program`, on the operating system `os`
    /// ([`std::env::consts::OS`]). The terminals that eat `Ctrl+6` say so
    /// through `TERM_PROGRAM`: `Apple_Terminal`, `zed` and `vscode` (Cursor
    /// sets `vscode` too); a multiplexer in between (`tmux`) sets its own name,
    /// and then the plain form is named.
    pub fn for_host(term_program: Option<&str>, os: &str) -> Self {
        match term_program {
            Some("Apple_Terminal" | "zed") => LeaderForm::Shifted,
            Some("vscode") if os != "macos" => LeaderForm::Shifted,
            _ => LeaderForm::Plain,
        }
    }

    /// The form for the terminal this process runs in.
    pub fn detect() -> Self {
        let term_program = std::env::var("TERM_PROGRAM").ok();
        Self::for_host(term_program.as_deref(), std::env::consts::OS)
    }

    /// How the leader 0x1E is written in this form.
    pub fn label(self) -> &'static str {
        match self {
            LeaderForm::Plain => "Ctrl+6",
            LeaderForm::Shifted => "Ctrl+Shift+6",
        }
    }
}

/// How the resolved leader is written: [`LeaderForm::label`] for the default
/// 0x1E (however it was bound, `Ctrl+^` or `Ctrl+6`), the keymap's form for
/// any other leader; `None` when the leader has no binding.
pub fn leader_label(keymap: &KeymapConfig, form: LeaderForm) -> Option<String> {
    let matchers = keymap.get_matchers(KeyboardOperation::AhLeader);
    let leader = matchers.first()?;
    Some(if leader.is_ctrl_caret() {
        form.label().to_string()
    } else {
        key_label(leader)
    })
}

/// The status row's caption naming the resolved leader: `Ctrl+6 then key`
/// (LRK-AREQ5, `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ14): the
/// post-leader keys the shortcut widgets show are typed after it. `None`
/// when the leader has no binding.
pub fn leader_caption(keymap: &KeymapConfig, form: LeaderForm) -> Option<String> {
    leader_label(keymap, form).map(|leader| format!("{leader} then key"))
}

/// The caption's compact form, `Ctrl+6 …`, which the status row shows when
/// it is too narrow for [`leader_caption`] (SVSB-AREQ14).
pub fn leader_caption_short(keymap: &KeymapConfig, form: LeaderForm) -> Option<String> {
    leader_label(keymap, form).map(|leader| format!("{leader} \u{2026}"))
}

/// The leader alone (`Ctrl+6`).
pub fn leader_caption_key(keymap: &KeymapConfig, form: LeaderForm) -> Option<String> {
    leader_label(keymap, form)
}

/// The live recorder's shortcut widgets (SVSB-AREQ14), the same in both of
/// its views: the bell and `Alt+] Next in inbox` while an inbox source is
/// attached (`inbox_count`; LRK-AREQ7, no leader), New conversation and All
/// shortcuts by their post-leader keys (`keys:new-conversation`'s `n`, `?`,
/// which opens the command palette after the leader), and the leader the
/// caption names. Every key is the user's binding. The `tools` chips depend
/// on the session's configured tools, which the caller adds
/// ([`live_tool_chips`]).
pub fn live_status_shortcuts(
    keymap: &KeymapConfig,
    form: LeaderForm,
    inbox_count: Option<usize>,
) -> crate::view::status_bar::StatusShortcuts {
    use crate::view::status_bar::{HELP_KEY, ShortcutKey, StatusShortcuts};
    StatusShortcuts {
        inbox: inbox_count.map(|count| {
            (
                count,
                ShortcutKey::bare(
                    primary_key_label(keymap, KeyboardOperation::InboxNext).unwrap_or_default(),
                ),
            )
        }),
        new: Some(ShortcutKey::after_leader(
            command_key_label(keymap, KeyboardOperation::NewConversation).unwrap_or_default(),
        )),
        help: Some(ShortcutKey::after_leader(HELP_KEY)),
        leader: leader_label(keymap, form),
        tools: Vec::new(),
    }
}

/// The `tools` widget's chips in the live recorder's views (SVSB-AREQ13):
/// one per tool of `configured`, in its order, each with its follower as the
/// leader-mode row names it ([`command_key_label`]: the user's
/// `keys:open-workspace-*`, `t`, `g`, `e` by default), typed after the
/// leader. A tool whose follower the user unbound keeps its chip, with its
/// label alone.
pub fn live_tool_chips(
    keymap: &KeymapConfig,
    configured: &[WorkspaceTool],
) -> Vec<crate::view::status_bar::ToolChip> {
    use crate::view::status_bar::{ShortcutKey, ToolChip};
    configured
        .iter()
        .map(|&tool| ToolChip {
            tool,
            key: ShortcutKey::after_leader(
                command_key_label(keymap, tool.open_operation()).unwrap_or_default(),
            ),
        })
        .collect()
}

/// The `tools` widget's chips in a viewer without the live recorder's leader
/// (the post-record viewer, the `.ahr` replay viewer, whose leader opens only
/// its popups, LRK-AREQ9): one per tool of `configured`, with no key
/// (`Shell  Changes  Editor`, SVSB-AREQ13); they are clicked.
pub fn keyless_tool_chips(configured: &[WorkspaceTool]) -> Vec<crate::view::status_bar::ToolChip> {
    configured
        .iter()
        .map(|&tool| crate::view::status_bar::ToolChip::keyless(tool))
        .collect()
}

/// The `.ahr` replay viewer's shortcut widgets (SVSB-AREQ14): All shortcuts
/// by its own key (`?`; the replay viewer's leader reaches only its popups,
/// LRK-AREQ9) and the leader caption, which a click turns into leader mode.
pub fn replay_status_shortcuts(
    keymap: &KeymapConfig,
    form: LeaderForm,
) -> crate::view::status_bar::StatusShortcuts {
    crate::view::status_bar::StatusShortcuts {
        leader: leader_label(keymap, form),
        ..crate::view::status_bar::StatusShortcuts::without_leader(None)
    }
}

/// The leader-mode status row, as separate items in display order:
/// `h All commands`, then each [`LEADER_ROW`] command with its follower key,
/// then `Esc Cancel` (LRK-AREQ5). A command without a binding is left out.
/// The row of a session with no hub to read its account from and no
/// workspace tool configured, which lists no `a Account` and no tool
/// ([`leader_followers_offering`]).
pub fn leader_followers(keymap: &KeymapConfig) -> Vec<String> {
    leader_followers_offering(keymap, false, &[])
}

/// [`leader_followers`] for a session whose account popup is offered
/// (`account_popup`): `a Account` follows `$ Cost`; and whose `tools` are
/// configured: `t Shell`, `g Changes` and `e Editor` follow `<view-switcher>
/// Views`, each while its tool is among `tools`
/// (`specs/Session-Viewer-Status-Bar.md` § Leader mode).
pub fn leader_followers_offering(
    keymap: &KeymapConfig,
    account_popup: bool,
    tools: &[WorkspaceTool],
) -> Vec<String> {
    let palette_key = primary_key_label(keymap, KeyboardOperation::OpenCommandPalette)
        .unwrap_or_else(|| "?".to_string());
    let mut items = vec![format!("{palette_key} All commands")];
    for item in LEADER_ROW {
        if item.operation == KeyboardOperation::ShowAccountPopup && !account_popup {
            continue;
        }
        if let Some((tool, _)) = WorkspaceTool::for_operation(item.operation) {
            if !tools.contains(&tool) {
                continue;
            }
        }
        let Some(mut key) = command_key_label(keymap, item.operation) else {
            continue;
        };
        if let Some(paired) = item.paired_with.and_then(|op| command_key_label(keymap, op)) {
            key = format!("{key}/{paired}");
        }
        items.push(format!("{key} {}", item.label));
    }
    items.push("Esc Cancel".to_string());
    items
}

/// The `.ahr` replay viewer's followers (`specs/ah-agent-record.md` §6.0.5
/// LRK-AREQ9): the only commands its leader reaches, the popups of its status
/// row. Any other key after the leader is discarded there.
pub const REPLAY_FOLLOWERS: [KeyboardOperation; 3] = [
    KeyboardOperation::ShowContextBreakdown,
    KeyboardOperation::ShowCostBreakdown,
    KeyboardOperation::ShowVersionPopup,
];

/// The replay viewer's leader-mode row items before `Esc Cancel`, in display
/// order (`specs/Session-Viewer-Status-Bar.md` § Leader mode, the replay
/// row). The version popup's follower is not listed: the version item at the
/// row's right end is its entry.
const REPLAY_LEADER_ROW: [(KeyboardOperation, &str); 2] = [
    (KeyboardOperation::ShowContextBreakdown, "Context"),
    (KeyboardOperation::ShowCostBreakdown, "Cost"),
];

/// The replay viewer's leader-mode row, as separate items in display order:
/// `c Context`, `$ Cost`, `Esc Cancel`, each named by its resolved follower
/// key. A follower without a binding is left out.
pub fn replay_leader_followers(keymap: &KeymapConfig) -> Vec<String> {
    REPLAY_LEADER_ROW
        .iter()
        .filter_map(|(operation, label)| {
            primary_key_label(keymap, *operation).map(|key| format!("{key} {label}"))
        })
        .chain(std::iter::once("Esc Cancel".to_string()))
        .collect()
}

/// The replay viewer's follower `key` names after the leader: one of
/// [`REPLAY_FOLLOWERS`], matched with or without Shift as every follower is
/// (LRK-AREQ2); `None` for any other key, which leader mode discards.
pub fn replay_follower_for(
    keymap: &KeymapConfig,
    key: &ratatui::crossterm::event::KeyEvent,
) -> Option<KeyboardOperation> {
    REPLAY_FOLLOWERS.into_iter().find(|operation| keymap.matches(*operation, key))
}

/// The leader-mode row's version item in its two forms, widest first
/// (`specs/Session-Viewer-Status-Bar.md` § The version item):
/// `Agent Harbor <version>`, then `<version>` alone. `version` is the local
/// version without its build metadata. The item never cuts the version: it
/// drops the prefix, then drops whole.
pub const VERSION_ITEM_PREFIX: &str = "Agent Harbor ";

/// See [`VERSION_ITEM_PREFIX`]: the item's forms for `version`, as
/// (prefix, version) pairs, widest first.
pub fn version_item_forms(version: &str) -> [(&'static str, String); 2] {
    [
        (VERSION_ITEM_PREFIX, version.to_string()),
        ("", version.to_string()),
    ]
}

/// One row of the command palette (LRK-AREQ4).
#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub operation: KeyboardOperation,
    /// The operation's description, as the `?` help names it.
    pub name: String,
    /// The full key sequence: `Ctrl+6 Tab`; the inbox commands without the
    /// leader (`Alt+]`). Empty when the command has no binding.
    pub keys: String,
}

/// Which of the live recorder's conditional commands a session offers. A
/// command it does not offer is neither listed in the palette nor resolved as
/// a follower of the leader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveCommandAvailability {
    /// An inbox source is attached: `keys:inbox-next` / `keys:inbox-prev`
    /// (LRK-AREQ7).
    pub inbox: bool,
    /// The session takes filesystem snapshots: `keys:show-recorded-changes`
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1).
    pub recorded_changes: bool,
    /// The session has a hub to read its account from, so the runway
    /// segment's popup exists: `keys:show-account-popup`
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ7).
    pub account_popup: bool,
    /// New conversation can act here: the session runs inside Agent Harbor's
    /// own multiplexer and records filesystem snapshots
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ18):
    /// `keys:new-conversation`.
    pub new_conversation: bool,
}

impl LiveCommandAvailability {
    /// Whether `operation` is offered.
    pub fn offers(self, operation: KeyboardOperation) -> bool {
        match operation {
            KeyboardOperation::ShowAccountPopup => self.account_popup,
            KeyboardOperation::ShowRecordedChanges => self.recorded_changes,
            KeyboardOperation::InboxNext | KeyboardOperation::InboxPrev => self.inbox,
            KeyboardOperation::NewConversation => self.new_conversation,
            _ => true,
        }
    }
}

/// The palette's rows: every command of [`LIVE_RECORDER_COMMANDS`] the
/// session offers, then the inbox commands while an inbox is available,
/// without the workspace tools; the session TUI's are
/// [`session_palette_entries`], and `ah session attach`'s are
/// [`attach_palette_entries`].
pub fn palette_entries(
    keymap: &KeymapConfig,
    available: LiveCommandAvailability,
    form: LeaderForm,
) -> Vec<PaletteEntry> {
    palette_entries_of(LIVE_RECORDER_COMMANDS.iter(), keymap, available, form)
}

/// The follower `ah session attach` reads for the switch to the AH TUI, after
/// the leader (`specs/TUI-Keyboard-Shortcuts.md` § The Leader Key in the Live
/// Recorder: attach reads the leader followed by `t` or `F4`). The attached
/// viewer's key scanner (`ah-cli`'s `session_attach_terminal`) matches this
/// constant's byte, independent of the keymap, and it is not the live
/// recorder's `keys:switch-to-ah-tui` (`Tab`).
pub const ATTACH_SWITCH_FOLLOWER: &str = "t";

/// The palette rows of `ah session attach`: [`palette_entries`], whose
/// switch row names the attached viewer's own follower
/// ([`ATTACH_SWITCH_FOLLOWER`], `Ctrl+6 t`) rather than the live recorder's
/// `Tab`, so the row says what the attached viewer does.
pub fn attach_palette_entries(
    keymap: &KeymapConfig,
    available: LiveCommandAvailability,
    form: LeaderForm,
) -> Vec<PaletteEntry> {
    let leader = leader_label(keymap, form);
    palette_entries(keymap, available, form)
        .into_iter()
        .map(|mut entry| {
            if entry.operation == KeyboardOperation::ToggleAgentActivityUi {
                entry.keys = match &leader {
                    Some(leader) => format!("{leader} {ATTACH_SWITCH_FOLLOWER}"),
                    None => ATTACH_SWITCH_FOLLOWER.to_string(),
                };
            }
            entry
        })
        .collect()
}

/// The session TUI's palette rows (LRK-AREQ4): [`palette_entries`] with the
/// workspace tools' commands ([`WORKSPACE_TOOL_COMMANDS`]) after the live
/// recorder's. They are listed whether or not a tool is configured: the
/// palette lists every command, and an unconfigured tool's command reports
/// the key to set (TWT-AREQ2).
pub fn session_palette_entries(
    keymap: &KeymapConfig,
    available: LiveCommandAvailability,
    form: LeaderForm,
) -> Vec<PaletteEntry> {
    palette_entries_of(session_commands(), keymap, available, form)
}

/// The palette's rows for `commands`, then the inbox commands while an inbox
/// is available.
fn palette_entries_of<'a>(
    commands: impl Iterator<Item = &'a LiveCommand>,
    keymap: &KeymapConfig,
    available: LiveCommandAvailability,
    form: LeaderForm,
) -> Vec<PaletteEntry> {
    let leader = leader_label(keymap, form);
    let offered = commands.filter(|cmd| available.offers(cmd.operation));
    let behind_leader = offered.map(|cmd| {
        let keys = match (&leader, command_key_label(keymap, cmd.operation)) {
            (Some(leader), Some(key)) => format!("{leader} {key}"),
            (None, Some(key)) => key,
            (_, None) => String::new(),
        };
        (cmd.operation, keys)
    });
    let inbox = INBOX_STEPS
        .iter()
        .filter(|step| available.offers(step.operation()))
        .map(|step| {
            (
                step.operation(),
                primary_key_label(keymap, step.operation()).unwrap_or_default(),
            )
        });
    behind_leader
        .chain(inbox)
        .map(|(operation, keys)| PaletteEntry {
            operation,
            name: palette_name(operation).to_string(),
            keys,
        })
        .collect()
}

/// A command's name in the palette: the `?` help's, with the WebUI's term
/// where the session viewer names the command differently from the
/// dashboard (SVSB-AREQ1): drafting a new task is New conversation here.
fn palette_name(operation: KeyboardOperation) -> &'static str {
    match operation {
        KeyboardOperation::DraftNewTask => crate::view::status_bar::NEW_LABEL,
        other => other.english_description(),
    }
}

/// The command palette's state: the search typed so far and the selection
/// (LRK-AREQ4).
#[derive(Debug, Clone)]
pub struct CommandPalette {
    all: Vec<PaletteEntry>,
    query: String,
    /// The selected command; always one of the listed entries while any is.
    selected: Option<KeyboardOperation>,
}

impl CommandPalette {
    /// A palette over `entries` with an empty search, selecting the first.
    pub fn new(entries: Vec<PaletteEntry>) -> Self {
        let selected = entries.first().map(|e| e.operation);
        Self {
            all: entries,
            query: String::new(),
            selected,
        }
    }

    /// The search typed so far.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether `entry` is listed under the current search: its name contains
    /// every typed word, case-insensitively.
    fn is_listed(&self, entry: &PaletteEntry) -> bool {
        let name = entry.name.to_lowercase();
        self.query.to_lowercase().split_whitespace().all(|word| name.contains(word))
    }

    /// The listed entries, in palette order.
    pub fn entries(&self) -> Vec<&PaletteEntry> {
        self.all.iter().filter(|e| self.is_listed(e)).collect()
    }

    /// The selected entry, `None` when nothing is listed.
    pub fn selected(&self) -> Option<&PaletteEntry> {
        let selected = self.selected?;
        self.all.iter().find(|e| e.operation == selected && self.is_listed(e))
    }

    /// The selected entry's position in [`Self::entries`].
    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        self.entries().iter().position(|e| e.operation == selected)
    }

    /// Keep the selection on a listed entry: unchanged while it stays listed,
    /// otherwise the first listed one.
    fn reselect(&mut self) {
        if self.selected().is_none() {
            self.selected = self.entries().first().map(|e| e.operation);
        }
    }

    /// Type `c` into the search.
    pub fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.reselect();
    }

    /// Delete the search's last character.
    pub fn backspace(&mut self) {
        self.query.pop();
        self.reselect();
    }

    /// Move the selection by `delta` listed entries, stopping at either end.
    fn move_selection(&mut self, delta: isize) {
        let listed: Vec<KeyboardOperation> = self.entries().iter().map(|e| e.operation).collect();
        let Some(last) = listed.len().checked_sub(1) else {
            return;
        };
        let at = self.selected_index().unwrap_or(0);
        let next = at.saturating_add_signed(delta).min(last);
        self.selected = Some(listed[next]);
    }

    pub fn select_previous(&mut self) {
        self.move_selection(-1);
    }

    pub fn select_next(&mut self) {
        self.move_selection(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(op: KeyboardOperation, name: &str) -> PaletteEntry {
        PaletteEntry {
            operation: op,
            name: name.to_string(),
            keys: String::new(),
        }
    }

    /// The selection stays put while listed, jumps to the first listed entry
    /// otherwise, and an empty list selects nothing; Up/Down stop at the ends.
    #[test]
    fn palette_selection_follows_the_search() {
        let mut p = CommandPalette::new(vec![
            entry(KeyboardOperation::FocusDashboard, "Dashboard"),
            entry(KeyboardOperation::DraftNewTask, "New task"),
            entry(
                KeyboardOperation::OpenViewSwitcher,
                "Open the view switcher",
            ),
        ]);
        p.select_previous();
        assert_eq!(p.selected_index(), Some(0));
        p.select_next();
        p.select_next();
        p.select_next();
        assert_eq!(
            p.selected().map(|e| e.operation),
            Some(KeyboardOperation::OpenViewSwitcher)
        );
        p.push_char('t');
        // "Dashboard" has no t; the switcher is still listed and selected.
        assert_eq!(p.entries().len(), 2);
        assert_eq!(
            p.selected().map(|e| e.operation),
            Some(KeyboardOperation::OpenViewSwitcher)
        );
        for c in "ask".chars() {
            p.push_char(c);
        }
        assert_eq!(
            p.selected().map(|e| e.operation),
            Some(KeyboardOperation::DraftNewTask)
        );
        p.push_char('z');
        assert!(p.entries().is_empty() && p.selected().is_none());
        p.select_next();
        p.backspace();
        assert_eq!(
            p.selected().map(|e| e.operation),
            Some(KeyboardOperation::DraftNewTask)
        );
    }

    /// The leader-mode row names the mnemonic followers first, pairs the
    /// scroll keys and follows overrides (`specs/Session-Viewer-Status-Bar.md`
    /// § Leader mode).
    #[test]
    fn leader_followers_name_resolved_keys_in_order() {
        let keymap = KeymapConfig::default();
        assert_eq!(
            leader_followers(&keymap),
            vec![
                "h All commands",
                "Tab Switch to AH TUI",
                "c Context",
                "$ Cost",
                "F10 Close session",
                "F6 Views",
                "PgUp/PgDn Scroll",
                "Esc Cancel",
            ]
        );
        assert_eq!(
            leader_caption(&keymap, LeaderForm::Plain).as_deref(),
            Some("Ctrl+6 then key")
        );
        let no_leader = KeymapConfig {
            ah_leader: Some(Vec::new()),
            ..KeymapConfig::default()
        };
        assert_eq!(leader_caption(&no_leader, LeaderForm::Plain), None);
        assert_eq!(leader_caption_key(&no_leader, LeaderForm::Plain), None);
        assert_eq!(
            leader_caption_key(&keymap, LeaderForm::Plain).as_deref(),
            Some("Ctrl+6")
        );
        let entries = palette_entries(&no_leader, ALL, LeaderForm::Plain);
        assert_eq!(
            entries[0].keys, "Tab",
            "without a leader the bare follower is shown"
        );
    }

    /// `a Account` follows `$ Cost` exactly while the account popup is
    /// offered, with the resolved key of an override, and the palette lists
    /// "Show the session's account" with the leader exactly then
    /// (`specs/Session-Viewer-Status-Bar.md` § Leader mode).
    #[test]
    fn the_account_follower_is_listed_while_the_popup_is_offered() {
        let keymap = KeymapConfig::default();
        let offered = leader_followers_offering(&keymap, true, &[]);
        assert_eq!(
            offered,
            vec![
                "h All commands",
                "Tab Switch to AH TUI",
                "c Context",
                "$ Cost",
                "a Account",
                "F10 Close session",
                "F6 Views",
                "PgUp/PgDn Scroll",
                "Esc Cancel",
            ]
        );
        assert!(
            !leader_followers_offering(&keymap, false, &[])
                .iter()
                .any(|f| f.ends_with("Account"))
        );
        let rebound = KeymapConfig {
            show_account_popup: Some(vec![
                crate::settings::KeyBinding::from_string("Ctrl+A")
                    .expect("parse")
                    .to_matcher()
                    .expect("matcher"),
            ]),
            ..KeymapConfig::default()
        };
        assert!(
            leader_followers_offering(&rebound, true, &[])
                .iter()
                .any(|f| f == "Ctrl+A Account"),
            "an override is named as the keymap writes it"
        );
        let without = LiveCommandAvailability {
            account_popup: false,
            ..ALL
        };
        assert!(
            palette_entries(&keymap, without, LeaderForm::Plain)
                .iter()
                .all(|e| e.operation != KeyboardOperation::ShowAccountPopup),
            "not offered, not listed"
        );
        let entry = palette_entries(&keymap, ALL, LeaderForm::Plain)
            .into_iter()
            .find(|e| e.operation == KeyboardOperation::ShowAccountPopup)
            .expect("offered, listed");
        assert_eq!(
            (entry.name.as_str(), entry.keys.as_str()),
            ("Show the session's account", "Ctrl+6 a")
        );
    }

    /// LRK-AREQ2: the caption names the form the operator types in each host:
    /// `Ctrl+Shift+6` where the terminal takes `Ctrl+6` for itself
    /// (Terminal.app, Zed, VS Code and Cursor off macOS), `Ctrl+6` elsewhere,
    /// including behind tmux, which sets `TERM_PROGRAM` to its own name.
    #[test]
    fn the_leader_caption_names_the_form_each_host_delivers() {
        let keymap = KeymapConfig::default();
        let cases = [
            (None, "linux", "Ctrl+6"),
            (Some("tmux"), "linux", "Ctrl+6"),
            (Some("iTerm.app"), "macos", "Ctrl+6"),
            (Some("ghostty"), "macos", "Ctrl+6"),
            (Some("WezTerm"), "linux", "Ctrl+6"),
            (Some("vscode"), "macos", "Ctrl+6"),
            (Some("Apple_Terminal"), "macos", "Ctrl+Shift+6"),
            (Some("zed"), "macos", "Ctrl+Shift+6"),
            (Some("vscode"), "linux", "Ctrl+Shift+6"),
            (Some("vscode"), "windows", "Ctrl+Shift+6"),
        ];
        for (term_program, os, leader) in cases {
            let form = LeaderForm::for_host(term_program, os);
            assert_eq!(
                leader_caption(&keymap, form),
                Some(format!("{leader} then key")),
                "{term_program:?} on {os}"
            );
            assert_eq!(
                leader_caption_short(&keymap, form),
                Some(format!("{leader} \u{2026}")),
                "{term_program:?} on {os}"
            );
            assert_eq!(
                leader_caption_key(&keymap, form).as_deref(),
                Some(leader),
                "{term_program:?} on {os}"
            );
            let palette = palette_entries(&keymap, ALL, form);
            assert_eq!(
                palette[0].keys,
                format!("{leader} Tab"),
                "{term_program:?} on {os}"
            );
        }
        // A leader bound to another key is named as the keymap writes it.
        let other = KeymapConfig {
            ah_leader: Some(vec![
                crate::settings::KeyBinding::from_string("Ctrl+]")
                    .expect("parse")
                    .to_matcher()
                    .expect("matcher"),
            ]),
            ..KeymapConfig::default()
        };
        assert_eq!(
            leader_caption_key(&other, LeaderForm::Shifted).as_deref(),
            Some("Ctrl+]")
        );
    }

    /// Every conditional command offered, with an inbox attached.
    const ALL: LiveCommandAvailability = LiveCommandAvailability {
        inbox: true,
        recorded_changes: true,
        account_popup: true,
        new_conversation: true,
    };
    /// A session that takes snapshots, without an inbox.
    const NO_INBOX: LiveCommandAvailability = LiveCommandAvailability {
        inbox: false,
        recorded_changes: true,
        account_popup: true,
        new_conversation: true,
    };

    /// M16 (SVSB-AREQ18): New conversation is listed only where it is
    /// offered, and its absence changes no other row.
    #[test]
    fn the_palette_lists_new_conversation_only_where_it_is_offered() {
        let keymap = KeymapConfig::default();
        let with = palette_entries(&keymap, ALL, LeaderForm::Plain);
        let without = palette_entries(
            &keymap,
            LiveCommandAvailability {
                new_conversation: false,
                ..ALL
            },
            LeaderForm::Plain,
        );
        let ops = |entries: &[PaletteEntry]| -> Vec<KeyboardOperation> {
            entries.iter().map(|e| e.operation).collect()
        };
        let (with, without) = (ops(&with), ops(&without));
        let new = KeyboardOperation::NewConversation;
        assert!(with.contains(&new), "listed where it is offered");
        assert!(!without.contains(&new), "not listed where it is not");
        let others: Vec<_> = with.iter().copied().filter(|op| *op != new).collect();
        assert_eq!(without, others);
    }

    /// The palette lists every command once, and the inbox commands only while
    /// an inbox is available, with their bare keys.
    #[test]
    fn palette_lists_every_command_and_inbox_only_when_available() {
        let keymap = KeymapConfig::default();
        let without = palette_entries(&keymap, NO_INBOX, LeaderForm::Plain);
        assert_eq!(without.len(), LIVE_RECORDER_COMMANDS.len());
        // Every bound command is the leader and its follower; the cost
        // popup's checkbox has no default key (SVSB-AREQ6 names none) and is
        // listed with none.
        assert!(
            without.iter().all(|e| e.keys.starts_with("Ctrl+6 ")
                || (e.keys.is_empty() && e.operation == KeyboardOperation::ToggleRealCost)),
            "{without:#?}"
        );
        // The popups and the switch are named by their mnemonic followers.
        let keys_of = |op| {
            without
                .iter()
                .find(|e| e.operation == op)
                .map(|e| e.keys.as_str())
                .unwrap_or("")
        };
        assert_eq!(keys_of(KeyboardOperation::ShowContextBreakdown), "Ctrl+6 c");
        assert_eq!(keys_of(KeyboardOperation::ShowCostBreakdown), "Ctrl+6 $");
        assert_eq!(keys_of(KeyboardOperation::ShowVersionPopup), "Ctrl+6 v");
        assert_eq!(keys_of(KeyboardOperation::ShowAccountPopup), "Ctrl+6 a");
        assert_eq!(
            keys_of(KeyboardOperation::ToggleAgentActivityUi),
            "Ctrl+6 Tab"
        );
        assert!(
            without.iter().all(|e| e.operation != KeyboardOperation::ToggleContextSidebar),
            "F2's sidebar is not a command of the live recorder: {without:#?}"
        );
        let with = palette_entries(&keymap, ALL, LeaderForm::Plain);
        let inbox: Vec<_> = with.iter().skip(without.len()).map(|e| e.keys.as_str()).collect();
        assert_eq!(inbox, vec!["Alt+]", "Alt+["]);
    }

    /// A session without snapshots is not offered the recorded-changes
    /// command (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1); every other
    /// command stays.
    #[test]
    fn palette_offers_recorded_changes_only_with_snapshots() {
        let keymap = KeymapConfig::default();
        let lists_it = |available| {
            palette_entries(&keymap, available, LeaderForm::Plain)
                .iter()
                .any(|e| e.operation == KeyboardOperation::ShowRecordedChanges)
        };
        assert!(lists_it(NO_INBOX));
        let no_snapshots = LiveCommandAvailability {
            inbox: false,
            recorded_changes: false,
            account_popup: true,
            new_conversation: true,
        };
        assert!(!lists_it(no_snapshots));
        assert_eq!(
            palette_entries(&keymap, no_snapshots, LeaderForm::Plain).len(),
            LIVE_RECORDER_COMMANDS.len() - 1
        );
    }

    /// The workspace tools' followers follow `F6 Views`, each only while its
    /// tool is configured, in the spec's order whatever order they are given
    /// in (`specs/Session-Viewer-Status-Bar.md` § Leader mode).
    #[test]
    fn leader_followers_list_only_the_configured_tools() {
        let keymap = KeymapConfig::default();
        let all = leader_followers_offering(
            &keymap,
            false,
            &[
                WorkspaceTool::Editor,
                WorkspaceTool::Terminal,
                WorkspaceTool::Changes,
            ],
        );
        assert_eq!(
            all,
            vec![
                "h All commands",
                "Tab Switch to AH TUI",
                "c Context",
                "$ Cost",
                "F10 Close session",
                "F6 Views",
                "t Shell",
                "g Changes",
                "e Editor",
                "PgUp/PgDn Scroll",
                "Esc Cancel",
            ]
        );
        let some = leader_followers_offering(&keymap, false, &[WorkspaceTool::Editor]);
        assert!(some.iter().any(|f| f == "e Editor"), "{some:?}");
        assert!(
            !some.iter().any(|f| f == "t Shell" || f == "g Changes"),
            "{some:?}"
        );
        assert!(
            !leader_followers(&keymap).iter().any(|f| f.ends_with("Shell")),
            "no tool configured, none listed"
        );
    }

    /// `ah session attach` switches on leader `t` (or `F4`), not on the live
    /// recorder's `Tab`, and its palette says so; every other row is the
    /// shared palette's (`specs/TUI-Keyboard-Shortcuts.md`).
    #[test]
    fn attach_palette_names_attachs_own_switch_follower() {
        let keymap = KeymapConfig::default();
        let shared = palette_entries(&keymap, NO_INBOX, LeaderForm::Plain);
        let attach = attach_palette_entries(&keymap, NO_INBOX, LeaderForm::Plain);
        assert_eq!(attach.len(), shared.len());
        for (a, s) in attach.iter().zip(&shared) {
            if a.operation == KeyboardOperation::ToggleAgentActivityUi {
                assert_eq!(a.keys, "Ctrl+6 t");
                assert_eq!(s.keys, "Ctrl+6 Tab", "the live recorder's is Tab");
            } else {
                assert_eq!((&a.name, &a.keys), (&s.name, &s.keys));
            }
        }
        assert!(attach.iter().any(|e| e.operation == KeyboardOperation::ToggleAgentActivityUi));
    }

    /// The session palette adds the workspace tools after the live
    /// recorder's commands: each open-or-focus command by its follower, each
    /// "Open another …" without a key; the attach viewer's rows have none.
    #[test]
    fn session_palette_adds_the_workspace_tools() {
        let keymap = KeymapConfig::default();
        let shared = palette_entries(&keymap, NO_INBOX, LeaderForm::Plain);
        let session = session_palette_entries(&keymap, NO_INBOX, LeaderForm::Plain);
        assert_eq!(session.len(), shared.len() + WORKSPACE_TOOL_COMMANDS.len());
        assert!(
            shared.iter().all(|e| WorkspaceTool::for_operation(e.operation).is_none()),
            "{shared:#?}"
        );
        let tools: Vec<(&str, &str)> = session[shared.len()..]
            .iter()
            .map(|e| (e.name.as_str(), e.keys.as_str()))
            .collect();
        assert_eq!(
            tools,
            vec![
                (
                    "Open (or focus) a terminal in the task's workspace",
                    "Ctrl+6 t"
                ),
                (
                    "Open (or focus) the configured VCS changes viewer on the task's branch",
                    "Ctrl+6 g"
                ),
                (
                    "Open (or focus) the configured editor on the task's workspace",
                    "Ctrl+6 e"
                ),
                ("Open another terminal", ""),
                ("Open another changes viewer", ""),
                ("Open another editor", ""),
            ]
        );
    }
}
