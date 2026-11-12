// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The branch dialog as an instance of the picker
//!
//! This module is what the branch dialog of the task entry adds to the
//! [picker](crate::view_model::picker) (`specs/TUI-PRD.md`, "Picker Dialog" and
//! `specs/Task-Entry-TUI-PRD.md` §6.3.2): its items, its match field, its
//! default order, what it disables and how its rows look. The filter, the
//! highlight, the keys, the mouse and the drawing are the picker's.
//!
//! - **Items**: the selected repository's branches, one row each, with a state
//!   icon, a marker on the checked-out branch, the ahead/behind counts and the
//!   age of the tip commit. Remote-tracking branches are not offered.
//! - **Match field**: the branch name.
//! - **Default order**: the current branch, then the default branch, then
//!   [`BranchSortOrder`] (most recent tip commit first by default).
//! - **Disabled items**: in `in-place` working copy mode every branch but the
//!   checked-out one, with the reason [`IN_PLACE_REASON`] (TPK-AREQ4).
//! - **Choosing**: the item's id is the branch name; the dashboard sets the
//!   draft's branch from it.

use ah_repo::{VcsBranchInfo, VcsBranchState};
use ratatui::style::Color;
use std::time::SystemTime;

use super::picker::{PickerItem, PickerOptions, PickerSegment, PickerViewModel};

/// Why the other branches are disabled in `in-place` working copy mode
/// (`specs/Task-Entry-TUI-PRD.md` §6.3.2, `specs/TUI-PRD.md` TPK-AREQ4).
pub const IN_PLACE_REASON: &str = "in-place mode works on the checked-out branch";

/// Display item for a single branch in the selector list
#[derive(Debug, Clone, PartialEq)]
pub struct BranchDisplayItem {
    /// Branch name (e.g., "main", "feature/new-ui")
    pub name: String,

    /// Whether this is the currently checked-out branch
    pub is_current: bool,

    /// Whether this is the default/primary branch
    pub is_default: bool,

    /// Whether this branch is protected
    pub is_protected: bool,

    /// Icon to display based on branch state
    pub icon: BranchIcon,

    /// Current lifecycle state of the branch
    pub state: BranchState,

    /// Ahead/behind counts relative to upstream (+N -M format)
    pub ahead_behind: Option<String>,

    /// Number of commits ahead of upstream
    pub ahead_count: Option<usize>,

    /// Number of commits behind upstream
    pub behind_count: Option<usize>,

    /// Whether this is a remote-tracking branch
    pub is_remote: bool,

    /// Remote name (e.g., "origin") if tracking
    pub remote: Option<String>,

    /// Tip commit time for sorting by recency
    pub tip_commit_time: Option<SystemTime>,

    /// First line of the tip commit message
    pub tip_commit_message: Option<String>,
}

/// Branch state mirroring `VcsBranchState` for display purposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchState {
    /// Branch is actively being worked on.
    #[default]
    Active,

    /// Branch has been merged into the default branch.
    Merged,

    /// Branch has not been updated in a long time.
    Stale,

    /// Branch state cannot be determined.
    Unknown,
}

impl From<VcsBranchState> for BranchState {
    fn from(state: VcsBranchState) -> Self {
        match state {
            VcsBranchState::Active => Self::Active,
            VcsBranchState::Merged => Self::Merged,
            VcsBranchState::Stale => Self::Stale,
            VcsBranchState::Unknown => Self::Unknown,
        }
    }
}

impl std::str::FromStr for BranchState {
    type Err = std::convert::Infallible;

    /// Parses a branch state from a string representation.
    ///
    /// Accepts lowercase state names: "active", "merged", "stale", "unknown".
    /// Returns `Unknown` for any unrecognized value (never fails).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            "active" => Self::Active,
            "merged" => Self::Merged,
            "stale" => Self::Stale,
            _ => Self::Unknown,
        })
    }
}

/// Icon indicators for branch state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchIcon {
    /// Default/primary branch (*)
    Default,
    /// Currently checked-out/active branch (○)
    #[default]
    Active,
    /// Merged branch (✓)
    Merged,
    /// Stale branch (!)
    Stale,
    /// Protected branch (◈)
    Protected,
    /// Remote-tracking branch (→)
    Remote,
    /// Unknown state (?)
    Unknown,
}

impl BranchIcon {
    /// Get the display character for this icon.
    /// Uses simple ASCII/Unicode symbols that work in all terminals
    /// and are styled with colors by the rendering code.
    pub fn as_char(&self) -> char {
        match self {
            Self::Default => '*',   // Current/default branch
            Self::Active => '○',    // Active branch (U+25CB WHITE CIRCLE)
            Self::Merged => '✓',    // Merged branch (U+2713 CHECK MARK)
            Self::Stale => '!',     // Stale branch
            Self::Protected => '◈', // Protected branch (U+25C8 WHITE DIAMOND CONTAINING BLACK SMALL DIAMOND)
            Self::Remote => '→',    // Remote branch (U+2192 RIGHTWARDS ARROW)
            Self::Unknown => '?',   // Unknown state
        }
    }

    /// Get a fallback ASCII character for terminals without Unicode support
    pub fn as_ascii(&self) -> char {
        match self {
            Self::Default => '*',
            Self::Active => 'o',
            Self::Merged => '+',
            Self::Stale => '!',
            Self::Protected => '#',
            Self::Remote => '>',
            Self::Unknown => '?',
        }
    }

    /// The colour of the icon: it carries the branch's state.
    pub fn color(&self) -> Color {
        match self {
            Self::Default => Color::Green,
            Self::Active => Color::Cyan,
            Self::Merged => Color::Magenta,
            Self::Stale => Color::Yellow,
            Self::Protected => Color::Blue,
            Self::Remote => Color::Gray,
            Self::Unknown => Color::Gray,
        }
    }
}

/// The default order of the branch dialog (the current branch and then the
/// default branch always lead).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchSortOrder {
    /// Sort by last commit time (most recent first)
    #[default]
    RecentFirst,
    /// Sort alphabetically by name
    Alphabetical,
    /// Sort by state (active first, then merged, then stale)
    ByState,
}

/// Format the ahead/behind counts as `+N -M`.
fn format_ahead_behind(ahead: Option<usize>, behind: Option<usize>) -> Option<String> {
    match (ahead, behind) {
        (Some(ahead), Some(behind)) => Some(format!("+{ahead} -{behind}")),
        (Some(ahead), None) => Some(format!("+{ahead}")),
        (None, Some(behind)) => Some(format!("-{behind}")),
        (None, None) => None,
    }
}

/// Convert a domain `Branch` (what `LocalBranchesEnumerator` returns, with all
/// its metadata) to a display item. Also used by the branch creation dialog.
pub fn display_item_from_domain_branch(branch: &ah_domain_types::Branch) -> BranchDisplayItem {
    let state = match branch.state.as_str() {
        "merged" => BranchState::Merged,
        "stale" => BranchState::Stale,
        "unknown" => BranchState::Unknown,
        _ => BranchState::Active,
    };
    // The current, protected and default branches have their own icons; the
    // others show their state, where an unknown one reads as active.
    let icon = if branch.is_current {
        BranchIcon::Active
    } else if branch.is_protected {
        BranchIcon::Protected
    } else if branch.is_default {
        BranchIcon::Default
    } else {
        match state {
            BranchState::Merged => BranchIcon::Merged,
            BranchState::Stale => BranchIcon::Stale,
            _ => BranchIcon::Active,
        }
    };
    BranchDisplayItem {
        name: branch.name.clone(),
        is_current: branch.is_current,
        is_default: branch.is_default,
        is_protected: branch.is_protected,
        icon,
        state,
        ahead_behind: format_ahead_behind(branch.ahead_count, branch.behind_count),
        ahead_count: branch.ahead_count,
        behind_count: branch.behind_count,
        is_remote: false,
        remote: None,
        // Convert the tip commit time from a unix timestamp.
        tip_commit_time: branch
            .tip_commit_time
            .map(|ts| std::time::UNIX_EPOCH + std::time::Duration::from_secs(ts as u64)),
        tip_commit_message: branch.tip_commit_message.clone(),
    }
}

/// Convert a `VcsBranchInfo` to a display item. `current_branch` names the
/// checked-out branch when the caller knows it better than the branch flags.
pub fn display_item_from_vcs_branch(
    branch: &VcsBranchInfo,
    current_branch: Option<&str>,
) -> BranchDisplayItem {
    let is_current = current_branch.map(|c| c == branch.name).unwrap_or(false) || branch.is_current;
    let state = BranchState::from(branch.state);
    // The current branch takes priority, then protected, default and remote
    // ones, then the state.
    let icon = if is_current {
        BranchIcon::Active
    } else if branch.is_protected {
        BranchIcon::Protected
    } else if branch.is_default {
        BranchIcon::Default
    } else if branch.is_remote {
        BranchIcon::Remote
    } else {
        match state {
            BranchState::Active => BranchIcon::Active,
            BranchState::Merged => BranchIcon::Merged,
            BranchState::Stale => BranchIcon::Stale,
            BranchState::Unknown => BranchIcon::Unknown,
        }
    };
    BranchDisplayItem {
        name: branch.name.clone(),
        is_current,
        is_default: branch.is_default,
        is_protected: branch.is_protected,
        icon,
        state,
        ahead_behind: format_ahead_behind(branch.ahead_count, branch.behind_count),
        ahead_count: branch.ahead_count,
        behind_count: branch.behind_count,
        is_remote: branch.is_remote,
        remote: branch.remote.clone(),
        tip_commit_time: branch.tip_commit_time,
        tip_commit_message: branch.tip_commit_message.clone(),
    }
}

/// Determine the appropriate icon for an `ah_domain_types::Branch`.
///
/// The current branch takes priority, then protected, then default branches,
/// then the branch's state. Public for the view models that work with the
/// domain types directly (for example to update a draft card when branches
/// load).
pub fn determine_icon_for_branch(branch: &ah_domain_types::Branch) -> BranchIcon {
    if branch.is_current {
        return BranchIcon::Active;
    }
    if branch.is_protected {
        return BranchIcon::Protected;
    }
    if branch.is_default {
        return BranchIcon::Default;
    }
    // `BranchState::from_str` is infallible (its error type is `Infallible`).
    match branch.state.parse::<BranchState>().unwrap_or_default() {
        BranchState::Active => BranchIcon::Active,
        BranchState::Merged => BranchIcon::Merged,
        BranchState::Stale => BranchIcon::Stale,
        BranchState::Unknown => BranchIcon::Unknown,
    }
}

/// Format a tip commit time as a relative time string (`5m ago`).
pub fn format_relative_time(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return String::new();
    };
    let secs = SystemTime::now().duration_since(time).unwrap_or_default().as_secs();
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 604800 {
        format!("{}d ago", secs / 86400)
    } else if secs < 2592000 {
        format!("{}w ago", secs / 604800)
    } else if secs < 31536000 {
        format!("{}mo ago", secs / 2592000)
    } else {
        format!("{}y ago", secs / 31536000)
    }
}

/// Put the branches into the dialog's default order: the current branch, then
/// the default branch, then by `order`.
pub fn sort_branches(items: &mut [BranchDisplayItem], order: BranchSortOrder) {
    let state_rank = |state: &BranchState| match state {
        BranchState::Active => 0,
        BranchState::Merged => 1,
        BranchState::Stale => 2,
        BranchState::Unknown => 3,
    };
    items.sort_by(|a, b| {
        // `false < true`, so compare reversed to lead with the flagged ones.
        b.is_current
            .cmp(&a.is_current)
            .then_with(|| b.is_default.cmp(&a.is_default))
            .then_with(|| match order {
                BranchSortOrder::RecentFirst => b.tip_commit_time.cmp(&a.tip_commit_time),
                BranchSortOrder::Alphabetical => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                BranchSortOrder::ByState => state_rank(&a.state).cmp(&state_rank(&b.state)),
            })
    });
}

/// What limits the choice of branch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BranchRestriction {
    /// Any branch can be chosen.
    #[default]
    None,
    /// `in-place` working copy mode: the agent works directly on the
    /// repository, so only the checked-out branch can be chosen. `checked_out`
    /// names it when the caller knows it by name; the branch flagged current
    /// is the checked-out one as well.
    InPlace {
        /// The checked-out branch's name, if known.
        checked_out: Option<String>,
    },
}

impl BranchRestriction {
    /// Whether `branch` is excluded by the restriction.
    fn excludes(&self, branch: &BranchDisplayItem) -> bool {
        match self {
            BranchRestriction::None => false,
            BranchRestriction::InPlace { checked_out } => {
                !(branch.is_current || checked_out.as_deref() == Some(branch.name.as_str()))
            }
        }
    }
}

/// The picker item of a branch: the id and the only match field are the name;
/// the row is the state icon, the name, a check mark on the current branch, the
/// ahead/behind counts and the age of the tip commit. A branch the
/// `restriction` excludes is disabled with the reason.
pub fn branch_picker_item(
    branch: &BranchDisplayItem,
    restriction: &BranchRestriction,
) -> PickerItem {
    let mut item = PickerItem::new(branch.name.clone(), branch.name.clone()).with_leading(
        PickerSegment::colored(branch.icon.as_char().to_string(), branch.icon.color()),
    );
    if branch.is_current {
        item = item.with_trailing(PickerSegment::colored(" ✓", Color::Green));
    }
    if let Some(ahead_behind) = &branch.ahead_behind {
        item = item.with_trailing(PickerSegment::muted(format!(" {ahead_behind}")));
    }
    let age = format_relative_time(branch.tip_commit_time);
    if !age.is_empty() {
        item = item.with_trailing(PickerSegment::muted(format!(" ({age})")));
    }
    if restriction.excludes(branch) {
        item = item.disabled(IN_PLACE_REASON);
    }
    item
}

/// The options of the branch dialog. The title names the repository, or the
/// in-place mode when that restricts the choice.
pub fn branch_picker_options(
    repository_name: Option<&str>,
    restriction: &BranchRestriction,
) -> PickerOptions {
    let title = match (restriction, repository_name) {
        (BranchRestriction::InPlace { .. }, _) => "Branch Selection (In-Place Mode)".to_string(),
        (BranchRestriction::None, Some(name)) => format!("Select Branch — {name}"),
        (BranchRestriction::None, None) => "Select Branch".to_string(),
    };
    PickerOptions {
        placeholder: "Type to search branches...".to_string(),
        loading_text: "Loading branches...".to_string(),
        empty_text: "No branches found.".to_string(),
        no_match_text: "No branches match your search.".to_string(),
        extra_hints: vec![("Ctrl+N".to_string(), "New".to_string())],
        header_action: Some(" + New ".to_string()),
        ..PickerOptions::new(title)
    }
}

/// The branch dialog over `items`, in the default order given by `order`.
///
/// Remote-tracking branches are left out (the dialog never offered them). The
/// highlight starts on the first branch that can be chosen, which is the
/// checked-out one.
pub fn branch_picker(
    mut items: Vec<BranchDisplayItem>,
    order: BranchSortOrder,
    repository_name: Option<&str>,
    restriction: &BranchRestriction,
) -> PickerViewModel {
    items.retain(|branch| !branch.is_remote);
    sort_branches(&mut items, order);
    let picker_items: Vec<PickerItem> =
        items.iter().map(|branch| branch_picker_item(branch, restriction)).collect();
    let first_enabled = picker_items.iter().find(|item| item.is_enabled()).map(|i| i.id.clone());
    let mut picker = PickerViewModel::new(
        branch_picker_options(repository_name, restriction),
        picker_items,
    );
    if let Some(id) = first_enabled {
        picker.highlight_id(&id);
    }
    picker
}

/// The branch dialog over domain branches, as the dashboard loads them.
pub fn branch_picker_from_domain_branches(
    branches: &[ah_domain_types::Branch],
    repository_name: Option<&str>,
    restriction: &BranchRestriction,
) -> PickerViewModel {
    branch_picker(
        branches.iter().map(display_item_from_domain_branch).collect(),
        BranchSortOrder::default(),
        repository_name,
        restriction,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_model::picker::{PickerInput, PickerOutcome};

    fn branch(name: &str, is_current: bool, is_default: bool) -> BranchDisplayItem {
        BranchDisplayItem {
            name: name.to_string(),
            is_current,
            is_default,
            is_protected: false,
            icon: if is_default {
                BranchIcon::Default
            } else {
                BranchIcon::Active
            },
            state: BranchState::Active,
            ahead_behind: None,
            ahead_count: None,
            behind_count: None,
            is_remote: false,
            remote: None,
            tip_commit_time: Some(SystemTime::now()),
            tip_commit_message: None,
        }
    }

    fn ids(picker: &PickerViewModel) -> Vec<&str> {
        picker.visible_items().map(|i| i.id.as_str()).collect()
    }

    fn vcs_branch(name: &str, is_current: bool, is_default: bool) -> VcsBranchInfo {
        VcsBranchInfo {
            name: name.to_string(),
            is_current,
            is_default,
            is_protected: false,
            tip_commit: None,
            tip_commit_message: None,
            tip_commit_time: Some(SystemTime::now()),
            ahead_count: None,
            behind_count: None,
            is_remote: false,
            remote: None,
            upstream: None,
            state: VcsBranchState::Active,
        }
    }

    #[test]
    fn current_then_default_then_the_sort_order() {
        let picker = branch_picker(
            vec![
                branch("aaa", false, false),
                branch("bbb", true, false),
                branch("ccc", false, true),
            ],
            BranchSortOrder::Alphabetical,
            None,
            &BranchRestriction::None,
        );
        assert_eq!(ids(&picker), vec!["bbb", "ccc", "aaa"]);
    }

    #[test]
    fn recent_first_orders_by_tip_commit_time() {
        let now = SystemTime::now();
        let mut old = branch("old", false, false);
        old.tip_commit_time = Some(now - std::time::Duration::from_secs(1000));
        let mut new = branch("new", false, false);
        new.tip_commit_time = Some(now);
        let picker = branch_picker(
            vec![old, new],
            BranchSortOrder::RecentFirst,
            None,
            &BranchRestriction::None,
        );
        assert_eq!(ids(&picker), vec!["new", "old"]);
    }

    #[test]
    fn remote_tracking_branches_are_not_offered() {
        let mut remote = branch("origin/main", false, false);
        remote.is_remote = true;
        let picker = branch_picker(
            vec![branch("main", true, true), remote],
            BranchSortOrder::default(),
            None,
            &BranchRestriction::None,
        );
        assert_eq!(ids(&picker), vec!["main"]);
    }

    #[test]
    fn in_place_lists_the_other_branches_disabled_with_the_reason() {
        let picker = branch_picker(
            vec![
                branch("main", true, true),
                branch("develop", false, false),
                branch("feature/x", false, false),
            ],
            BranchSortOrder::Alphabetical,
            Some("repo"),
            &BranchRestriction::InPlace {
                checked_out: Some("main".to_string()),
            },
        );
        assert_eq!(ids(&picker), vec!["main", "develop", "feature/x"]);
        let reasons: Vec<Option<&str>> =
            picker.visible_items().map(|i| i.disabled_reason.as_deref()).collect();
        assert_eq!(
            reasons,
            vec![None, Some(IN_PLACE_REASON), Some(IN_PLACE_REASON)]
        );
        assert_eq!(picker.options().title, "Branch Selection (In-Place Mode)");
    }

    #[test]
    fn in_place_uses_the_named_branch_when_none_is_flagged_current() {
        let picker = branch_picker(
            vec![branch("main", false, true), branch("develop", false, false)],
            BranchSortOrder::Alphabetical,
            None,
            &BranchRestriction::InPlace {
                checked_out: Some("develop".to_string()),
            },
        );
        let enabled: Vec<&str> = picker
            .items()
            .iter()
            .filter(|i| i.is_enabled())
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(enabled, vec!["develop"]);
        // The highlight starts on the branch that can be chosen.
        assert_eq!(picker.highlighted_item().unwrap().id, "develop");
    }

    #[test]
    fn in_place_without_a_known_checked_out_branch_disables_every_branch() {
        let mut picker = branch_picker(
            vec![branch("main", false, true), branch("develop", false, false)],
            BranchSortOrder::Alphabetical,
            None,
            &BranchRestriction::InPlace { checked_out: None },
        );
        assert!(picker.items().iter().all(|i| !i.is_enabled()));
        assert_eq!(picker.handle(PickerInput::Activate), PickerOutcome::Refused);
    }

    #[test]
    fn title_names_the_repository() {
        assert_eq!(
            branch_picker_options(None, &BranchRestriction::None).title,
            "Select Branch"
        );
        assert_eq!(
            branch_picker_options(Some("my-repo"), &BranchRestriction::None).title,
            "Select Branch — my-repo"
        );
    }

    #[test]
    fn the_row_shows_the_checked_out_marker_ahead_behind_and_age() {
        let mut current = branch("main", true, true);
        current.ahead_behind = Some("+2 -1".to_string());
        current.tip_commit_time = Some(SystemTime::now() - std::time::Duration::from_secs(300));
        let item = branch_picker_item(&current, &BranchRestriction::None);
        let trailing: Vec<&str> = item.trailing.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(trailing, vec![" ✓", " +2 -1", " (5m ago)"]);
    }

    #[test]
    fn icons_have_glyphs() {
        assert_eq!(BranchIcon::Default.as_char(), '*');
        assert_eq!(BranchIcon::Active.as_char(), '○');
        assert_eq!(BranchIcon::Merged.as_char(), '✓');
        assert_eq!(BranchIcon::Stale.as_char(), '!');
        assert_eq!(BranchIcon::Default.as_ascii(), '*');
    }

    #[test]
    fn format_relative_time_buckets() {
        let now = SystemTime::now();
        assert_eq!(format_relative_time(Some(now)), "just now");
        let ago = |secs| Some(now - std::time::Duration::from_secs(secs));
        assert_eq!(format_relative_time(ago(300)), "5m ago");
        assert_eq!(format_relative_time(ago(7200)), "2h ago");
        assert_eq!(format_relative_time(ago(172800)), "2d ago");
        assert_eq!(format_relative_time(None), "");
    }

    #[test]
    fn vcs_branches_pick_their_icons_by_priority() {
        let item = display_item_from_vcs_branch(&vcs_branch("main", false, true), Some("feature"));
        assert_eq!(item.icon, BranchIcon::Default);
        let item =
            display_item_from_vcs_branch(&vcs_branch("feature", false, false), Some("feature"));
        assert!(item.is_current);
        assert_eq!(item.icon, BranchIcon::Active);
    }

    #[test]
    fn branch_state_from_vcs() {
        assert_eq!(
            BranchState::from(VcsBranchState::Active),
            BranchState::Active
        );
        assert_eq!(
            BranchState::from(VcsBranchState::Merged),
            BranchState::Merged
        );
        assert_eq!(BranchState::from(VcsBranchState::Stale), BranchState::Stale);
        assert_eq!(
            BranchState::from(VcsBranchState::Unknown),
            BranchState::Unknown
        );
        assert_eq!(
            "bogus".parse::<BranchState>().unwrap(),
            BranchState::Unknown
        );
    }
}
