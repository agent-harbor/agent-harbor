// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder's Agent Harbor commands: the leader key, the command
//! palette and the inbox keys of its native view
//! (`specs/ah-agent-record.md` §6.0.5, LRK-AREQ1..7).
//!
//! In the live recorder's native view every key is the agent's; Agent
//! Harbor's commands are reached as `keys:ah-leader` followed by the
//! command's own key. [`LIVE_RECORDER_COMMANDS`] is the one table of those
//! commands: the command palette lists it ([`palette_entries`]), the
//! leader-mode status row names its prominent members ([`leader_followers`])
//! and the follower resolution walks it
//! (`SwitchableSession::handle_live_key`). The key routing itself lives on
//! `SwitchableSession`, which owns both views; this module holds the
//! terminal-agnostic data and the palette model.

use crate::settings::{KeyMatcher, KeyboardOperation, KeymapConfig};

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

/// The inbox order the viewer navigates (the server's inbox of
/// `specs/Inbox-Prioritization.md`). While one is attached to the live
/// recorder `Alt+]`/`Alt+[` need no leader and the status row shows the
/// `‹ N ›` segment (LRK-AREQ7). Nothing attaches one in production yet:
/// `ah inbox` is still Proposed.
pub trait InboxSource: Send {
    /// The number of items in the inbox: the `N` of `‹ N ›`.
    fn count(&self) -> usize;
    /// Show the next / previous item's session.
    fn step(&mut self, step: InboxStep);
}

/// A short label naming a command on the leader-mode status row.
#[derive(Debug, Clone, Copy)]
pub struct FollowerHint {
    /// What the row says after the key (`Switch to AH TUI`).
    pub label: &'static str,
    /// A second command shown under the same label, its key joined with `/`
    /// (`PgUp/PgDn Scroll`); that command then carries no hint of its own.
    pub paired_with: Option<KeyboardOperation>,
}

/// One Agent Harbor command of the live recorder.
#[derive(Debug, Clone, Copy)]
pub struct LiveCommand {
    pub operation: KeyboardOperation,
    /// Present for the commands the leader-mode status row lists (LRK-AREQ5).
    pub follower: Option<FollowerHint>,
}

const fn command(operation: KeyboardOperation) -> LiveCommand {
    LiveCommand {
        operation,
        follower: None,
    }
}

const fn follower(operation: KeyboardOperation, label: &'static str) -> LiveCommand {
    LiveCommand {
        operation,
        follower: Some(FollowerHint {
            label,
            paired_with: None,
        }),
    }
}

/// Every Agent Harbor command the live recorder offers behind the leader, in
/// palette order: every command the session viewer's native view bound to a
/// bare key before §6.0.5, except the ones that stayed the agent's (the
/// arrows, `Tab`, `Enter`: `AGENT_PTY_PASSTHROUGH_OPERATIONS`) and `Esc`,
/// which cancels leader mode; and the context breakdown
/// (`keys:toggle-context-sidebar`, `specs/Session-Viewer-Status-Bar.md`
/// SVSB-AREQ3), which opens its popup over the native view. A follower is
/// resolved against this table only, so a command missing here is
/// unreachable in the live recorder. The
/// leader-mode status row lists the ones with a [`FollowerHint`], in this
/// order (LRK-AREQ5: toggle, close, views, scroll).
///
/// The follower resolution takes the first command whose key matches, and a
/// cursor-key binding also matches with Shift, so the snapshot navigation
/// (`Ctrl+Shift+Up/Down`) comes before the three-line scrolls (`Ctrl+Up/Down`);
/// a letter binding matches either case, so the recorded-changes modal
/// (`Ctrl+Shift+S`) comes before the search (`Ctrl+S`).
pub const LIVE_RECORDER_COMMANDS: &[LiveCommand] = &[
    follower(KeyboardOperation::ToggleAgentActivityUi, "Switch to AH TUI"),
    follower(KeyboardOperation::CloseSessionToDashboard, "Close session"),
    command(KeyboardOperation::FocusDashboard),
    follower(KeyboardOperation::OpenViewSwitcher, "Views"),
    LiveCommand {
        operation: KeyboardOperation::ScrollUpOneScreen,
        follower: Some(FollowerHint {
            label: "Scroll",
            paired_with: Some(KeyboardOperation::ScrollDownOneScreen),
        }),
    },
    command(KeyboardOperation::ScrollDownOneScreen),
    command(KeyboardOperation::MoveToBeginningOfDocument),
    command(KeyboardOperation::MoveToEndOfDocument),
    command(KeyboardOperation::ShowRecordedChanges),
    command(KeyboardOperation::IncrementalSearchForward),
    command(KeyboardOperation::MoveToPreviousSnapshot),
    command(KeyboardOperation::MoveToNextSnapshot),
    command(KeyboardOperation::ScrollUpThreeLines),
    command(KeyboardOperation::ScrollDownThreeLines),
    command(KeyboardOperation::DraftNewTask),
    command(KeyboardOperation::ShowExecutionFollower),
    command(KeyboardOperation::ToggleContextSidebar),
    command(KeyboardOperation::ShowCostBreakdown),
    command(KeyboardOperation::ToggleRealCost),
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

/// The status row's caption naming the resolved leader:
/// `Ctrl+^ to execute AH commands` (LRK-AREQ5). `None` when the leader has
/// no binding.
pub fn leader_caption(keymap: &KeymapConfig) -> Option<String> {
    primary_key_label(keymap, KeyboardOperation::AhLeader)
        .map(|leader| format!("{leader} to execute AH commands"))
}

/// The caption's short form, `Ctrl+^ AH commands`, which the status row
/// shows when it is too narrow for [`leader_caption`] (LRK-AREQ5).
pub fn leader_caption_short(keymap: &KeymapConfig) -> Option<String> {
    primary_key_label(keymap, KeyboardOperation::AhLeader)
        .map(|leader| format!("{leader} AH commands"))
}

/// The caption's shortest form, the leader alone (`Ctrl+^`), which the status
/// row shows when it is too narrow for [`leader_caption_short`] beside the
/// halts and changes in their compact forms
/// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow", step
/// 5).
pub fn leader_caption_key(keymap: &KeymapConfig) -> Option<String> {
    primary_key_label(keymap, KeyboardOperation::AhLeader)
}

/// The leader-mode status row, as separate items in display order:
/// `? All commands`, then each [`FollowerHint`] of
/// [`LIVE_RECORDER_COMMANDS`] with its resolved key, then `Esc Cancel`
/// (LRK-AREQ5). A command without a binding is left out.
pub fn leader_followers(keymap: &KeymapConfig) -> Vec<String> {
    let mut items = vec!["? All commands".to_string()];
    for cmd in LIVE_RECORDER_COMMANDS {
        let Some(hint) = cmd.follower else {
            continue;
        };
        let Some(mut key) = primary_key_label(keymap, cmd.operation) else {
            continue;
        };
        if let Some(paired) = hint.paired_with.and_then(|op| primary_key_label(keymap, op)) {
            key = format!("{key}/{paired}");
        }
        items.push(format!("{key} {}", hint.label));
    }
    items.push("Esc Cancel".to_string());
    items
}

/// One row of the command palette (LRK-AREQ4).
#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub operation: KeyboardOperation,
    /// The operation's description, as the `?` help names it.
    pub name: String,
    /// The full key sequence: `Ctrl+^ F4`; the inbox commands without the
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
}

impl LiveCommandAvailability {
    /// Whether `operation` is offered.
    pub fn offers(self, operation: KeyboardOperation) -> bool {
        match operation {
            KeyboardOperation::ShowRecordedChanges => self.recorded_changes,
            KeyboardOperation::InboxNext | KeyboardOperation::InboxPrev => self.inbox,
            _ => true,
        }
    }
}

/// The palette's rows: every command of [`LIVE_RECORDER_COMMANDS`] the
/// session offers, then the inbox commands while an inbox is available.
pub fn palette_entries(
    keymap: &KeymapConfig,
    available: LiveCommandAvailability,
) -> Vec<PaletteEntry> {
    let leader = primary_key_label(keymap, KeyboardOperation::AhLeader);
    let offered = LIVE_RECORDER_COMMANDS.iter().filter(|cmd| available.offers(cmd.operation));
    let behind_leader = offered.map(|cmd| {
        let keys = match (&leader, primary_key_label(keymap, cmd.operation)) {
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
            name: operation.english_description().to_string(),
            keys,
        })
        .collect()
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

    /// The leader-mode row pairs the scroll keys and follows overrides.
    #[test]
    fn leader_followers_name_resolved_keys_in_order() {
        let keymap = KeymapConfig::default();
        assert_eq!(
            leader_followers(&keymap),
            vec![
                "? All commands",
                "F4 Switch to AH TUI",
                "F10 Close session",
                "F6 Views",
                "PgUp/PgDn Scroll",
                "Esc Cancel",
            ]
        );
        assert_eq!(
            leader_caption(&keymap).as_deref(),
            Some("Ctrl+^ to execute AH commands")
        );
        let no_leader = KeymapConfig {
            ah_leader: Some(Vec::new()),
            ..KeymapConfig::default()
        };
        assert_eq!(leader_caption(&no_leader), None);
        assert_eq!(leader_caption_key(&no_leader), None);
        assert_eq!(leader_caption_key(&keymap).as_deref(), Some("Ctrl+^"));
        let entries = palette_entries(&no_leader, ALL);
        assert_eq!(
            entries[0].keys, "F4",
            "without a leader the bare key is shown"
        );
    }

    /// Every conditional command offered, with an inbox attached.
    const ALL: LiveCommandAvailability = LiveCommandAvailability {
        inbox: true,
        recorded_changes: true,
    };
    /// A session that takes snapshots, without an inbox.
    const NO_INBOX: LiveCommandAvailability = LiveCommandAvailability {
        inbox: false,
        recorded_changes: true,
    };

    /// The palette lists every command once, and the inbox commands only while
    /// an inbox is available, with their bare keys.
    #[test]
    fn palette_lists_every_command_and_inbox_only_when_available() {
        let keymap = KeymapConfig::default();
        let without = palette_entries(&keymap, NO_INBOX);
        assert_eq!(without.len(), LIVE_RECORDER_COMMANDS.len());
        // Every bound command is the leader and its key; the cost popup's
        // two commands have no default key (SVSB-AREQ6 names none) and are
        // listed with none.
        assert!(
            without.iter().all(|e| e.keys.starts_with("Ctrl+^ ")
                || (e.keys.is_empty()
                    && matches!(
                        e.operation,
                        KeyboardOperation::ShowCostBreakdown | KeyboardOperation::ToggleRealCost
                    ))),
            "{without:#?}"
        );
        let with = palette_entries(&keymap, ALL);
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
            palette_entries(&keymap, available)
                .iter()
                .any(|e| e.operation == KeyboardOperation::ShowRecordedChanges)
        };
        assert!(lists_it(NO_INBOX));
        let no_snapshots = LiveCommandAvailability {
            inbox: false,
            recorded_changes: false,
        };
        assert!(!lists_it(no_snapshots));
        assert_eq!(
            palette_entries(&keymap, no_snapshots).len(),
            LIVE_RECORDER_COMMANDS.len() - 1
        );
    }
}
