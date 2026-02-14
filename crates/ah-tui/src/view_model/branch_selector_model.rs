// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch Selector ViewModel
//!
//! This module provides the view model for the branch selector widget,
//! part of the multi-repository support feature (Phase 4.5: Branch Management).
//!
//! ## Features
//!
//! - Fuzzy search by branch name
//! - Match highlighting for search results
//! - Virtual scrolling for large branch lists
//! - Branch state indicators (active, merged, stale)
//! - Keyboard navigation with arrow keys
//! - Ahead/behind count display (+N -M format)
//!
//! ## Architecture
//!
//! The branch selector uses the same MVVM pattern as other TUI components:
//! - `BranchSelectorViewModel`: Presentation state and UI logic
//! - `BranchDisplayItem`: Individual branch display information
//! - Integration with `VcsRepo` for data fetching

use ah_repo::{VcsBranchInfo, VcsBranchState};
use std::time::SystemTime;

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

    /// Match ranges for fuzzy search highlighting (start, end) pairs
    pub match_ranges: Vec<(usize, usize)>,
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
}

/// Branch selector sort options
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchSortOrder {
    /// Sort by last commit time (most recent first)
    #[default]
    RecentFirst,
    /// Sort alphabetically by name
    Alphabetical,
    /// Sort by state (active first, then merged, then stale)
    ByState,
    /// Sort by relevance (when searching)
    ByRelevance,
}

/// View model for the branch selector widget
#[derive(Debug, Clone)]
pub struct BranchSelectorViewModel {
    /// Current search/filter query
    pub search_query: String,

    /// All available branches (unfiltered)
    pub all_branches: Vec<BranchDisplayItem>,

    /// Filtered and sorted list based on search query
    pub filtered_branches: Vec<BranchDisplayItem>,

    /// Index of the currently selected item in the filtered list
    pub selected_index: usize,

    /// First visible index for virtual scrolling
    pub scroll_offset: usize,

    /// Number of visible items (set by view based on terminal height)
    pub visible_count: usize,

    /// Current sort order
    pub sort_order: BranchSortOrder,

    /// Whether the selector is in loading state
    pub is_loading: bool,

    /// Error message to display (if any)
    pub error_message: Option<String>,

    /// Current branch name (for highlighting)
    pub current_branch_name: Option<String>,

    /// Repository ID this branch selector is associated with
    pub repository_id: Option<String>,

    /// Repository name for display in the modal title
    pub repository_name: Option<String>,

    /// Whether to show remote branches
    pub show_remote_branches: bool,

    /// Whether the branch selector is restricted to the current branch only.
    /// This is set to `true` when the working copy mode is "in-place",
    /// which means the agent works directly on the repository without isolation
    /// and therefore cannot switch branches.
    pub is_in_place_restricted: bool,

    /// Hint message to display when the selector is in restricted mode.
    /// Explains why branch selection is disabled and how to enable it.
    pub restriction_hint: Option<String>,
}

impl Default for BranchSelectorViewModel {
    fn default() -> Self {
        Self {
            search_query: String::new(),
            all_branches: Vec::new(),
            filtered_branches: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            visible_count: 10,
            sort_order: BranchSortOrder::default(),
            is_loading: false,
            error_message: None,
            current_branch_name: None,
            repository_id: None,
            repository_name: None,
            show_remote_branches: false,
            is_in_place_restricted: false,
            restriction_hint: None,
        }
    }
}

impl BranchSelectorViewModel {
    /// Create a new branch selector view model
    pub fn new() -> Self {
        Self::default()
    }

    /// Create view model from domain Branch objects (from ah_domain_types)
    ///
    /// This method accepts the rich `Branch` type returned by `LocalBranchesEnumerator`,
    /// which includes all metadata (is_current, ahead/behind, timestamps, state).
    pub fn from_domain_branches(
        branches: Vec<ah_domain_types::Branch>,
        repo_id: Option<&str>,
        repo_name: Option<&str>,
    ) -> Self {
        let display_items: Vec<BranchDisplayItem> =
            branches.iter().map(Self::domain_branch_to_display_item).collect();

        // Find the current branch name from the branch data itself
        let current_branch_name = branches.iter().find(|b| b.is_current).map(|b| b.name.clone());

        let mut vm = Self {
            all_branches: display_items.clone(),
            filtered_branches: display_items,
            current_branch_name,
            repository_id: repo_id.map(String::from),
            repository_name: repo_name.map(String::from),
            ..Default::default()
        };

        vm.apply_sort();

        // Try to select the current branch (the one that's checked out in git)
        if let Some(ref current) = vm.current_branch_name {
            if let Some(pos) = vm.filtered_branches.iter().position(|b| b.name == *current) {
                vm.selected_index = pos;
            }
        }

        vm
    }

    /// Convert domain Branch to BranchDisplayItem
    fn domain_branch_to_display_item(branch: &ah_domain_types::Branch) -> BranchDisplayItem {
        // Parse state from string
        let state = match branch.state.as_str() {
            "merged" => BranchState::Merged,
            "stale" => BranchState::Stale,
            "unknown" => BranchState::Unknown,
            _ => BranchState::Active,
        };

        // Determine icon based on branch properties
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

        // Format ahead/behind display
        let ahead_behind = match (branch.ahead_count, branch.behind_count) {
            (Some(ahead), Some(behind)) => Some(format!("+{} -{}", ahead, behind)),
            (Some(ahead), None) => Some(format!("+{}", ahead)),
            (None, Some(behind)) => Some(format!("-{}", behind)),
            (None, None) => None,
        };

        // Convert tip_commit_time from Unix timestamp to SystemTime
        let tip_commit_time = branch
            .tip_commit_time
            .map(|ts| std::time::UNIX_EPOCH + std::time::Duration::from_secs(ts as u64));

        BranchDisplayItem {
            name: branch.name.clone(),
            is_current: branch.is_current,
            is_default: branch.is_default,
            is_protected: branch.is_protected,
            icon,
            state,
            ahead_behind,
            ahead_count: branch.ahead_count,
            behind_count: branch.behind_count,
            is_remote: false,
            remote: None,
            tip_commit_time,
            tip_commit_message: branch.tip_commit_message.clone(),
            match_ranges: Vec::new(),
        }
    }

    /// Convert domain Branch to BranchDisplayItem (public accessor for other modules)
    ///
    /// This is a public wrapper around the private conversion function, allowing
    /// other view models (like BranchCreationViewModel) to convert domain branches
    /// to display items without duplicating the conversion logic.
    pub fn domain_branch_to_display_item_public(
        branch: &ah_domain_types::Branch,
    ) -> BranchDisplayItem {
        Self::domain_branch_to_display_item(branch)
    }

    /// Create view model from a list of VcsBranchInfo objects
    pub fn from_branches(
        branches: Vec<VcsBranchInfo>,
        current_branch: Option<&str>,
        repo_id: Option<&str>,
        repo_name: Option<&str>,
    ) -> Self {
        let display_items: Vec<BranchDisplayItem> = branches
            .into_iter()
            .map(|branch| Self::vcs_branch_to_display_item(&branch, current_branch))
            .collect();

        let mut vm = Self {
            all_branches: display_items.clone(),
            filtered_branches: display_items,
            current_branch_name: current_branch.map(String::from),
            repository_id: repo_id.map(String::from),
            repository_name: repo_name.map(String::from),
            ..Default::default()
        };

        vm.apply_sort();

        // Try to select the current branch
        if let Some(current) = current_branch {
            if let Some(pos) = vm.filtered_branches.iter().position(|b| b.name == current) {
                vm.selected_index = pos;
            }
        }

        vm
    }

    /// Create view model from simple branch name strings (fallback for basic usage)
    pub fn from_branch_names(branch_names: Vec<String>, current_branch: Option<&str>) -> Self {
        let display_items: Vec<BranchDisplayItem> = branch_names
            .into_iter()
            .map(|name| {
                let is_current = current_branch.map(|c| c == name).unwrap_or(false);
                BranchDisplayItem {
                    name: name.clone(),
                    is_current,
                    is_default: name == "main" || name == "master",
                    is_protected: false,
                    icon: if is_current {
                        BranchIcon::Active
                    } else if name == "main" || name == "master" {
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
                    tip_commit_time: None,
                    tip_commit_message: None,
                    match_ranges: Vec::new(),
                }
            })
            .collect();

        let mut vm = Self {
            all_branches: display_items.clone(),
            filtered_branches: display_items,
            current_branch_name: current_branch.map(String::from),
            ..Default::default()
        };

        vm.apply_sort();

        // Try to select the current branch
        if let Some(current) = current_branch {
            if let Some(pos) = vm.filtered_branches.iter().position(|b| b.name == current) {
                vm.selected_index = pos;
            }
        }

        vm
    }

    /// Convert VcsBranchInfo to BranchDisplayItem
    fn vcs_branch_to_display_item(
        branch: &VcsBranchInfo,
        current_branch: Option<&str>,
    ) -> BranchDisplayItem {
        let is_current =
            current_branch.map(|c| c == branch.name).unwrap_or(false) || branch.is_current;
        let state = BranchState::from(branch.state);

        // Determine icon based on branch properties and state
        let icon = Self::determine_icon(branch, is_current, state);

        // Format ahead/behind display
        let ahead_behind = match (branch.ahead_count, branch.behind_count) {
            (Some(ahead), Some(behind)) => Some(format!("+{} -{}", ahead, behind)),
            (Some(ahead), None) => Some(format!("+{}", ahead)),
            (None, Some(behind)) => Some(format!("-{}", behind)),
            (None, None) => None,
        };

        BranchDisplayItem {
            name: branch.name.clone(),
            is_current,
            is_default: branch.is_default,
            is_protected: branch.is_protected,
            icon,
            state,
            ahead_behind,
            ahead_count: branch.ahead_count,
            behind_count: branch.behind_count,
            is_remote: branch.is_remote,
            remote: branch.remote.clone(),
            tip_commit_time: branch.tip_commit_time,
            tip_commit_message: branch.tip_commit_message.clone(),
            match_ranges: Vec::new(),
        }
    }

    /// Determine the appropriate icon for a branch
    fn determine_icon(branch: &VcsBranchInfo, is_current: bool, state: BranchState) -> BranchIcon {
        // Current branch takes priority
        if is_current {
            return BranchIcon::Active;
        }

        // Protected branches next
        if branch.is_protected {
            return BranchIcon::Protected;
        }

        // Default branch
        if branch.is_default {
            return BranchIcon::Default;
        }

        // Remote branches
        if branch.is_remote {
            return BranchIcon::Remote;
        }

        // State-based icons
        match state {
            BranchState::Active => BranchIcon::Active,
            BranchState::Merged => BranchIcon::Merged,
            BranchState::Stale => BranchIcon::Stale,
            BranchState::Unknown => BranchIcon::Unknown,
        }
    }

    /// Determine the appropriate icon for an `ah_domain_types::Branch`.
    ///
    /// This is a public helper for use by other view models that work with the
    /// domain types directly (e.g., updating draft cards when branches load).
    pub fn determine_icon_for_branch(branch: &ah_domain_types::Branch) -> BranchIcon {
        // Current branch takes priority
        if branch.is_current {
            return BranchIcon::Active;
        }

        // Protected branches next
        if branch.is_protected {
            return BranchIcon::Protected;
        }

        // Default branch
        if branch.is_default {
            return BranchIcon::Default;
        }

        // State-based icons
        // SAFETY: BranchState::from_str is infallible (uses Infallible error type)
        match branch.state.parse::<BranchState>().unwrap() {
            BranchState::Active => BranchIcon::Active,
            BranchState::Merged => BranchIcon::Merged,
            BranchState::Stale => BranchIcon::Stale,
            BranchState::Unknown => BranchIcon::Unknown,
        }
    }

    /// Set the search query and update filtered results
    pub fn set_search_query(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.apply_filter();
        self.apply_sort();

        // Reset selection to first item
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    /// Clear the search query
    pub fn clear_search(&mut self) {
        self.set_search_query("");
    }

    /// Apply the current filter to the branch list
    fn apply_filter(&mut self) {
        // Filter by remote setting first
        let base_branches: Vec<_> = self
            .all_branches
            .iter()
            .filter(|b| self.show_remote_branches || !b.is_remote)
            .cloned()
            .collect();

        if self.search_query.is_empty() {
            // No filter - show all (respecting remote setting)
            self.filtered_branches = base_branches;
            // Clear any match ranges
            for item in &mut self.filtered_branches {
                item.match_ranges.clear();
            }
        } else {
            let query_lower = self.search_query.to_lowercase();

            self.filtered_branches = base_branches
                .iter()
                .filter_map(|item| {
                    // Check for match in branch name
                    Self::fuzzy_match(&item.name, &query_lower).map(|(_, ranges)| {
                        let mut display_item = item.clone();
                        display_item.match_ranges = ranges;
                        display_item
                    })
                })
                .collect();
        }
    }

    /// Simple fuzzy matching that returns score and match ranges
    fn fuzzy_match(text: &str, query: &str) -> Option<(i32, Vec<(usize, usize)>)> {
        let text_lower = text.to_lowercase();

        // Exact substring match scores highest
        if let Some(pos) = text_lower.find(query) {
            let ranges = vec![(pos, pos + query.len())];
            return Some((100, ranges));
        }

        // Fuzzy character-by-character match
        let mut score = 0;
        let mut ranges = Vec::new();
        let mut query_chars = query.chars().peekable();
        let mut last_match_end: Option<usize> = None;

        for (i, c) in text_lower.chars().enumerate() {
            if let Some(&qc) = query_chars.peek() {
                if c == qc {
                    query_chars.next();
                    score += 10;

                    // Consecutive matches score bonus
                    if last_match_end == Some(i) {
                        score += 5;
                        // Extend the last range
                        if let Some((_, ref mut end)) = ranges.last_mut() {
                            *end = i + 1;
                        }
                    } else {
                        ranges.push((i, i + 1));
                    }
                    last_match_end = Some(i + 1);
                }
            }
        }

        // Only return if all query characters were matched
        if query_chars.peek().is_none() {
            Some((score, ranges))
        } else {
            None
        }
    }

    /// Apply current sort order
    fn apply_sort(&mut self) {
        match self.sort_order {
            BranchSortOrder::RecentFirst => {
                // Current branch first, then default, then by commit time
                self.filtered_branches.sort_by(|a, b| {
                    match (a.is_current, b.is_current) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    match (a.is_default, b.is_default) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    // Sort by tip commit time (most recent first)
                    b.tip_commit_time.cmp(&a.tip_commit_time)
                });
            }
            BranchSortOrder::Alphabetical => {
                // Current branch first, then default, then alphabetically
                self.filtered_branches.sort_by(|a, b| {
                    match (a.is_current, b.is_current) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    match (a.is_default, b.is_default) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    a.name.to_lowercase().cmp(&b.name.to_lowercase())
                });
            }
            BranchSortOrder::ByState => {
                // Current first, then default, then by state (active > merged > stale)
                self.filtered_branches.sort_by(|a, b| {
                    match (a.is_current, b.is_current) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    match (a.is_default, b.is_default) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    let state_order = |s: &BranchState| match s {
                        BranchState::Active => 0,
                        BranchState::Merged => 1,
                        BranchState::Stale => 2,
                        BranchState::Unknown => 3,
                    };
                    state_order(&a.state).cmp(&state_order(&b.state))
                });
            }
            BranchSortOrder::ByRelevance => {
                // Sort by match score when searching
                self.filtered_branches.sort_by(|a, b| {
                    match (a.is_current, b.is_current) {
                        (true, false) => return std::cmp::Ordering::Less,
                        (false, true) => return std::cmp::Ordering::Greater,
                        _ => {}
                    }
                    let a_score: usize = a.match_ranges.iter().map(|(s, e)| e - s).sum();
                    let b_score: usize = b.match_ranges.iter().map(|(s, e)| e - s).sum();
                    b_score.cmp(&a_score)
                });
            }
        }
    }

    /// Move selection up
    pub fn select_previous(&mut self) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
            self.ensure_visible();
        }
    }

    /// Move selection down
    pub fn select_next(&mut self) {
        if self.selected_index < self.filtered_branches.len().saturating_sub(1) {
            self.selected_index += 1;
            self.ensure_visible();
        }
    }

    /// Jump to first item
    pub fn select_first(&mut self) {
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    /// Jump to last item
    pub fn select_last(&mut self) {
        self.selected_index = self.filtered_branches.len().saturating_sub(1);
        self.ensure_visible();
    }

    /// Page up (move up by visible_count)
    pub fn page_up(&mut self) {
        let jump = self.visible_count.saturating_sub(1);
        self.selected_index = self.selected_index.saturating_sub(jump);
        self.ensure_visible();
    }

    /// Page down (move down by visible_count)
    pub fn page_down(&mut self) {
        let jump = self.visible_count.saturating_sub(1);
        self.selected_index =
            (self.selected_index + jump).min(self.filtered_branches.len().saturating_sub(1));
        self.ensure_visible();
    }

    /// Ensure the selected item is visible in the viewport
    fn ensure_visible(&mut self) {
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + self.visible_count {
            self.scroll_offset = self.selected_index - self.visible_count + 1;
        }
    }

    /// Get the currently selected branch item (if any)
    pub fn get_selected(&self) -> Option<&BranchDisplayItem> {
        self.filtered_branches.get(self.selected_index)
    }

    /// Get the name of the currently selected branch (if any)
    pub fn get_selected_name(&self) -> Option<&str> {
        self.get_selected().map(|item| item.name.as_str())
    }

    /// Get items visible in the current viewport for rendering
    pub fn get_visible_items(&self) -> &[BranchDisplayItem] {
        let start = self.scroll_offset;
        let end = (self.scroll_offset + self.visible_count).min(self.filtered_branches.len());
        &self.filtered_branches[start..end]
    }

    /// Toggle showing remote branches
    pub fn toggle_remote_branches(&mut self) {
        self.show_remote_branches = !self.show_remote_branches;
        self.apply_filter();
        self.apply_sort();

        // Reset selection if out of bounds
        if self.selected_index >= self.filtered_branches.len() {
            self.selected_index = self.filtered_branches.len().saturating_sub(1);
        }
        self.ensure_visible();
    }

    /// Check if there are any branches
    pub fn is_empty(&self) -> bool {
        self.all_branches.is_empty()
    }

    /// Get the total count of all branches
    pub fn total_count(&self) -> usize {
        self.all_branches.len()
    }

    /// Get the count of filtered branches
    pub fn filtered_count(&self) -> usize {
        self.filtered_branches.len()
    }

    /// Set the visible count (called by view when terminal size changes)
    pub fn set_visible_count(&mut self, count: usize) {
        self.visible_count = count;
        self.ensure_visible();
    }

    /// Update branches list (e.g., after refresh)
    pub fn update_branches(&mut self, branches: Vec<VcsBranchInfo>) {
        let current_selected_name = self.get_selected_name().map(String::from);

        self.all_branches = branches
            .into_iter()
            .map(|branch| {
                Self::vcs_branch_to_display_item(&branch, self.current_branch_name.as_deref())
            })
            .collect();

        self.apply_filter();
        self.apply_sort();

        // Try to restore selection
        if let Some(name) = current_selected_name {
            if let Some(pos) = self.filtered_branches.iter().position(|b| b.name == name) {
                self.selected_index = pos;
            }
        }
        self.ensure_visible();
    }

    /// Get display text for the modal title
    pub fn get_title(&self) -> String {
        if self.is_in_place_restricted {
            "Branch Selection (In-Place Mode)".to_string()
        } else if let Some(repo_name) = &self.repository_name {
            format!("Select Branch — {}", repo_name)
        } else {
            "Select Branch".to_string()
        }
    }

    /// Configure the selector for in-place working copy mode.
    ///
    /// When the working copy mode is "in-place", the agent works directly on the
    /// original repository without creating any isolated copy (worktree, cow-overlay, etc.).
    /// This means the user can only work on the currently checked-out branch.
    ///
    /// This method restricts the branch list to show only the current branch and
    /// sets a hint message explaining how to enable branch selection.
    pub fn set_in_place_restricted(&mut self, current_branch: Option<&str>) {
        self.is_in_place_restricted = true;
        self.restriction_hint = Some(
            "In-place mode works directly on your repository. \
            To select a different branch, change 'Working Copy Mode' \
            in Settings ( ⚙ ) to 'worktree', 'cow-overlay', etc."
                .to_string(),
        );

        // Filter branches to only show the current branch
        if let Some(current) = current_branch {
            self.filtered_branches.retain(|b| b.is_current || b.name == current);
            self.all_branches.retain(|b| b.is_current || b.name == current);
        } else {
            // If no current branch known, keep only branches marked as current
            self.filtered_branches.retain(|b| b.is_current);
            self.all_branches.retain(|b| b.is_current);
        }

        // Ensure selection is valid
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    /// Format tip commit time as relative time string
    pub fn format_relative_time(time: Option<SystemTime>) -> String {
        let Some(time) = time else {
            return String::new();
        };

        let now = SystemTime::now();
        let duration = now.duration_since(time).unwrap_or_default();
        let secs = duration.as_secs();

        if secs < 60 {
            "just now".to_string()
        } else if secs < 3600 {
            let mins = secs / 60;
            format!("{}m ago", mins)
        } else if secs < 86400 {
            let hours = secs / 3600;
            format!("{}h ago", hours)
        } else if secs < 604800 {
            let days = secs / 86400;
            format!("{}d ago", days)
        } else if secs < 2592000 {
            let weeks = secs / 604800;
            format!("{}w ago", weeks)
        } else if secs < 31536000 {
            let months = secs / 2592000;
            format!("{}mo ago", months)
        } else {
            let years = secs / 31536000;
            format!("{}y ago", years)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_branch(name: &str, is_current: bool, is_default: bool) -> BranchDisplayItem {
        BranchDisplayItem {
            name: name.to_string(),
            is_current,
            is_default,
            is_protected: false,
            icon: if is_current {
                BranchIcon::Active
            } else if is_default {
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
            match_ranges: Vec::new(),
        }
    }

    fn make_vcs_branch(name: &str, is_current: bool, is_default: bool) -> VcsBranchInfo {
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
    fn test_new_view_model() {
        let vm = BranchSelectorViewModel::new();
        assert!(vm.search_query.is_empty());
        assert!(vm.all_branches.is_empty());
        assert_eq!(vm.selected_index, 0);
    }

    #[test]
    fn test_from_branches() {
        let branches = vec![
            make_vcs_branch("main", false, true),
            make_vcs_branch("feature/test", true, false),
            make_vcs_branch("develop", false, false),
        ];

        let vm = BranchSelectorViewModel::from_branches(
            branches,
            Some("feature/test"),
            Some("repo-123"),
            Some("my-repo"),
        );

        assert_eq!(vm.all_branches.len(), 3);
        assert_eq!(vm.current_branch_name, Some("feature/test".to_string()));
        assert_eq!(vm.repository_id, Some("repo-123".to_string()));
        assert_eq!(vm.repository_name, Some("my-repo".to_string()));

        // Current branch should be selected initially
        assert_eq!(vm.get_selected_name(), Some("feature/test"));
    }

    #[test]
    fn test_from_branch_names() {
        let names = vec![
            "main".to_string(),
            "develop".to_string(),
            "feature".to_string(),
        ];
        let vm = BranchSelectorViewModel::from_branch_names(names, Some("develop"));

        assert_eq!(vm.all_branches.len(), 3);
        assert_eq!(vm.get_selected_name(), Some("develop"));
    }

    #[test]
    fn test_fuzzy_match_exact() {
        let result = BranchSelectorViewModel::fuzzy_match("feature/new-ui", "new");
        assert!(result.is_some());
        let (score, ranges) = result.unwrap();
        assert!(score >= 100); // Exact match scores high
        assert_eq!(ranges, vec![(8, 11)]);
    }

    #[test]
    fn test_fuzzy_match_partial() {
        let result = BranchSelectorViewModel::fuzzy_match("feature", "ftr");
        assert!(result.is_some());
        let (score, ranges) = result.unwrap();
        assert!(score > 0);
        assert!(!ranges.is_empty());
    }

    #[test]
    fn test_fuzzy_match_no_match() {
        let result = BranchSelectorViewModel::fuzzy_match("main", "xyz");
        assert!(result.is_none());
    }

    #[test]
    fn test_navigation() {
        let mut vm = BranchSelectorViewModel::new();
        vm.all_branches = vec![
            make_test_branch("branch1", false, false),
            make_test_branch("branch2", false, false),
            make_test_branch("branch3", false, false),
        ];
        vm.filtered_branches = vm.all_branches.clone();
        vm.visible_count = 10;

        assert_eq!(vm.selected_index, 0);

        vm.select_next();
        assert_eq!(vm.selected_index, 1);

        vm.select_next();
        assert_eq!(vm.selected_index, 2);

        vm.select_next(); // Should stay at 2 (end of list)
        assert_eq!(vm.selected_index, 2);

        vm.select_previous();
        assert_eq!(vm.selected_index, 1);

        vm.select_first();
        assert_eq!(vm.selected_index, 0);

        vm.select_last();
        assert_eq!(vm.selected_index, 2);
    }

    #[test]
    fn test_filter() {
        let mut vm = BranchSelectorViewModel::new();
        vm.all_branches = vec![
            make_test_branch("feature/login", false, false),
            make_test_branch("main", false, true),
            make_test_branch("feature/signup", false, false),
        ];
        vm.filtered_branches = vm.all_branches.clone();

        vm.set_search_query("feature");
        assert_eq!(vm.filtered_count(), 2); // "feature/login" and "feature/signup"

        vm.clear_search();
        assert_eq!(vm.filtered_count(), 3);
    }

    #[test]
    fn test_current_branch_sort_priority() {
        let mut vm = BranchSelectorViewModel::new();
        vm.all_branches = vec![
            make_test_branch("aaa", false, false),
            make_test_branch("bbb", true, false), // current
            make_test_branch("ccc", false, true), // default
        ];
        vm.filtered_branches = vm.all_branches.clone();
        vm.sort_order = BranchSortOrder::Alphabetical;
        vm.apply_sort();

        // Current should be first
        assert_eq!(vm.filtered_branches[0].name, "bbb");
        // Default should be second
        assert_eq!(vm.filtered_branches[1].name, "ccc");
    }

    #[test]
    fn test_icon_display() {
        assert_eq!(BranchIcon::Default.as_char(), '*');
        assert_eq!(BranchIcon::Active.as_char(), '○');
        assert_eq!(BranchIcon::Merged.as_char(), '✓');
        assert_eq!(BranchIcon::Stale.as_char(), '!');
        assert_eq!(BranchIcon::Default.as_ascii(), '*');
    }

    #[test]
    fn test_get_visible_items() {
        let mut vm = BranchSelectorViewModel::new();
        vm.all_branches = (0..20)
            .map(|i| make_test_branch(&format!("branch{}", i), false, false))
            .collect();
        vm.filtered_branches = vm.all_branches.clone();
        vm.visible_count = 5;
        vm.scroll_offset = 3;

        let visible = vm.get_visible_items();
        assert_eq!(visible.len(), 5);
        assert_eq!(visible[0].name, "branch3");
        assert_eq!(visible[4].name, "branch7");
    }

    #[test]
    fn test_toggle_remote_branches() {
        let mut vm = BranchSelectorViewModel::new();
        let mut remote_branch = make_test_branch("origin/main", false, false);
        remote_branch.is_remote = true;

        vm.all_branches = vec![
            make_test_branch("main", false, true),
            remote_branch,
            make_test_branch("develop", false, false),
        ];
        vm.filtered_branches = vm.all_branches.clone();
        vm.show_remote_branches = false;
        vm.apply_filter();

        // Without remote branches
        assert_eq!(vm.filtered_count(), 2);

        vm.toggle_remote_branches();

        // With remote branches
        assert_eq!(vm.filtered_count(), 3);
    }

    #[test]
    fn test_format_relative_time() {
        let now = SystemTime::now();

        // Just now
        assert_eq!(
            BranchSelectorViewModel::format_relative_time(Some(now)),
            "just now"
        );

        // Minutes ago
        let mins_ago = now - std::time::Duration::from_secs(300);
        assert_eq!(
            BranchSelectorViewModel::format_relative_time(Some(mins_ago)),
            "5m ago"
        );

        // Hours ago
        let hours_ago = now - std::time::Duration::from_secs(7200);
        assert_eq!(
            BranchSelectorViewModel::format_relative_time(Some(hours_ago)),
            "2h ago"
        );

        // Days ago
        let days_ago = now - std::time::Duration::from_secs(172800);
        assert_eq!(
            BranchSelectorViewModel::format_relative_time(Some(days_ago)),
            "2d ago"
        );

        // None
        assert_eq!(BranchSelectorViewModel::format_relative_time(None), "");
    }

    #[test]
    fn test_get_title() {
        let mut vm = BranchSelectorViewModel::new();
        assert_eq!(vm.get_title(), "Select Branch");

        vm.repository_name = Some("my-repo".to_string());
        assert_eq!(vm.get_title(), "Select Branch — my-repo");

        // In-place restricted mode overrides the title
        vm.is_in_place_restricted = true;
        assert_eq!(vm.get_title(), "Branch Selection (In-Place Mode)");
    }

    #[test]
    fn test_set_in_place_restricted() {
        let mut vm = BranchSelectorViewModel::new();
        vm.all_branches = vec![
            make_test_branch("main", true, true),
            make_test_branch("develop", false, false),
            make_test_branch("feature/x", false, false),
        ];
        vm.filtered_branches = vm.all_branches.clone();

        // Initial state
        assert!(!vm.is_in_place_restricted);
        assert!(vm.restriction_hint.is_none());
        assert_eq!(vm.filtered_count(), 3);

        // Set in-place restriction with a specific current branch
        vm.set_in_place_restricted(Some("main"));

        // Should now be restricted
        assert!(vm.is_in_place_restricted);
        assert!(vm.restriction_hint.is_some());
        assert!(vm.restriction_hint.as_ref().unwrap().contains("In-place mode"));
        assert!(vm.restriction_hint.as_ref().unwrap().contains("Settings"));

        // Should only show branches that are current or match the specified name
        assert_eq!(vm.filtered_count(), 1);
        assert_eq!(vm.filtered_branches[0].name, "main");

        // Selection should be reset
        assert_eq!(vm.selected_index, 0);
        assert_eq!(vm.scroll_offset, 0);
    }

    #[test]
    fn test_set_in_place_restricted_with_is_current_flag() {
        let mut vm = BranchSelectorViewModel::new();

        // Create branches where is_current is set on "develop" branch
        let mut develop = make_test_branch("develop", true, false);
        develop.is_current = true;

        vm.all_branches = vec![
            make_test_branch("main", false, true),
            develop,
            make_test_branch("feature/x", false, false),
        ];
        vm.filtered_branches = vm.all_branches.clone();

        // Set in-place restriction without specifying current branch name
        // It should use the is_current flag
        vm.set_in_place_restricted(None);

        assert!(vm.is_in_place_restricted);
        // Only the branch with is_current=true should remain
        assert_eq!(vm.filtered_count(), 1);
        assert_eq!(vm.filtered_branches[0].name, "develop");
    }

    #[test]
    fn test_branch_state_from_vcs() {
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
    }
}
