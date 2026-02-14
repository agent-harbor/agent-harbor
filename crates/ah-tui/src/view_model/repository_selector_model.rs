// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository Selector ViewModel
//!
//! This module provides the view model for the repository selector widget,
//! part of the multi-repository support feature (Phase 4: TUI Integration).
//!
//! ## Features
//!
//! - Fuzzy search across repository names, paths, and URLs
//! - Match highlighting for search results
//! - Virtual scrolling for large repository lists
//! - Repository state indicators (healthy, dirty, inaccessible)
//! - Keyboard navigation with Vim-style bindings
//! - Recently used repositories prioritization
//!
//! ## Architecture
//!
//! The repository selector uses the same MVVM pattern as other TUI components:
//! - `RepositorySelectorViewModel`: Presentation state and UI logic
//! - `RepositoryDisplayItem`: Individual repository display information
//! - Integration with `RepositoryRegistry` for data

use ah_core::RepositoryInfo;
use ah_domain_types::Repository;
use std::time::SystemTime;

/// Display item for a single repository in the selector list
#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryDisplayItem {
    /// Unique repository identifier
    pub id: String,

    /// Human-readable display name
    pub name: String,

    /// Repository path (may be truncated for display)
    pub path: String,

    /// Full path for tooltips
    pub full_path: String,

    /// Current branch name (if available)
    pub branch: Option<String>,

    /// Remote URL (if available)
    pub remote_url: Option<String>,

    /// Icon to display based on repository type and state
    pub icon: RepositoryIcon,

    /// Whether this item is currently selected
    pub is_selected: bool,

    /// Match ranges for fuzzy search highlighting (start, end) pairs
    pub match_ranges: Vec<(usize, usize)>,

    /// Last accessed time for sorting by recency
    pub last_accessed: SystemTime,

    /// Whether this repository is marked as a favorite/pinned
    pub is_pinned: bool,
}

/// Icon indicators for repository state and type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryIcon {
    /// Local repository in healthy state
    Local,
    /// Remote repository (has remote URL)
    Remote,
    /// Repository with uncommitted changes
    Dirty,
    /// Repository that cannot be accessed
    Inaccessible,
    /// Pinned/favorite repository
    Pinned,
    /// Unknown or indeterminate state
    Unknown,
}

impl RepositoryIcon {
    /// Get the display character for this icon
    pub fn as_char(&self) -> char {
        match self {
            Self::Local => '📁',
            Self::Remote => '🌐',
            Self::Dirty => '⚡',
            Self::Inaccessible => '⚠',
            Self::Pinned => '⭐',
            Self::Unknown => '❓',
        }
    }

    /// Get a fallback ASCII character for terminals without emoji support
    pub fn as_ascii(&self) -> char {
        match self {
            Self::Local => 'L',
            Self::Remote => 'R',
            Self::Dirty => '*',
            Self::Inaccessible => '!',
            Self::Pinned => '*',
            Self::Unknown => '?',
        }
    }
}

/// Repository selector sort options
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepositorySortOrder {
    /// Sort by last accessed time (most recent first)
    #[default]
    RecentFirst,
    /// Sort alphabetically by name
    Alphabetical,
    /// Sort by path
    ByPath,
    /// Sort by relevance (when searching)
    ByRelevance,
}

/// View model for the repository selector widget
#[derive(Debug, Clone)]
pub struct RepositorySelectorViewModel {
    /// Current search/filter query
    pub search_query: String,

    /// All available repositories (unfiltered)
    pub all_repositories: Vec<RepositoryDisplayItem>,

    /// Filtered and sorted list based on search query
    pub filtered_repositories: Vec<RepositoryDisplayItem>,

    /// Index of the currently selected item in the filtered list
    pub selected_index: usize,

    /// First visible index for virtual scrolling
    pub scroll_offset: usize,

    /// Number of visible items (set by view based on terminal height)
    pub visible_count: usize,

    /// Current sort order
    pub sort_order: RepositorySortOrder,

    /// Whether the selector is in loading state
    pub is_loading: bool,

    /// Error message to display (if any)
    pub error_message: Option<String>,

    /// Current repository (for highlighting)
    pub current_repository_id: Option<String>,
}

impl Default for RepositorySelectorViewModel {
    fn default() -> Self {
        Self {
            search_query: String::new(),
            all_repositories: Vec::new(),
            filtered_repositories: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            visible_count: 10,
            sort_order: RepositorySortOrder::default(),
            is_loading: false,
            error_message: None,
            current_repository_id: None,
        }
    }
}

impl RepositorySelectorViewModel {
    /// Create a new repository selector view model
    pub fn new() -> Self {
        Self::default()
    }

    /// Create view model from a list of repository info objects
    pub fn from_repositories(repos: Vec<RepositoryInfo>, current_repo_id: Option<&str>) -> Self {
        let display_items: Vec<RepositoryDisplayItem> = repos
            .into_iter()
            .map(|repo| Self::repository_to_display_item(&repo, current_repo_id))
            .collect();

        let mut vm = Self {
            all_repositories: display_items.clone(),
            filtered_repositories: display_items,
            current_repository_id: current_repo_id.map(String::from),
            ..Default::default()
        };

        vm.apply_sort();
        vm
    }

    /// Create view model from a list of simple Repository objects (from ah_domain_types).
    ///
    /// This is used when the TUI loads repositories via `RepositoriesEnumerator`,
    /// which returns the simpler `Repository` type rather than full `RepositoryInfo`.
    pub fn from_simple_repositories(repos: Vec<Repository>, current_repo_id: Option<&str>) -> Self {
        let display_items: Vec<RepositoryDisplayItem> = repos
            .into_iter()
            .map(|repo| Self::simple_repository_to_display_item(&repo, current_repo_id))
            .collect();

        let mut vm = Self {
            all_repositories: display_items.clone(),
            filtered_repositories: display_items,
            current_repository_id: current_repo_id.map(String::from),
            ..Default::default()
        };

        vm.apply_sort();
        vm
    }

    /// Convert simple Repository to RepositoryDisplayItem
    fn simple_repository_to_display_item(
        repo: &Repository,
        current_repo_id: Option<&str>,
    ) -> RepositoryDisplayItem {
        let is_current = current_repo_id.map(|id| id == repo.id).unwrap_or(false);

        // Determine icon based on whether repo has a remote URL
        let icon = if repo.url.is_empty() {
            RepositoryIcon::Local
        } else {
            RepositoryIcon::Remote
        };

        // Truncate path for display (keep last 40 chars or so)
        let full_path = repo.path.clone();
        let path = if full_path.len() > 40 {
            format!("...{}", &full_path[full_path.len() - 37..])
        } else {
            full_path.clone()
        };

        // Branch - use default_branch if available
        let branch = if repo.default_branch.is_empty() {
            None
        } else {
            Some(repo.default_branch.clone())
        };

        // Remote URL - use url if not empty
        let remote_url = if repo.url.is_empty() {
            None
        } else {
            Some(repo.url.clone())
        };

        // Convert last_accessed from unix timestamp to SystemTime
        let last_accessed = if repo.last_accessed > 0 {
            std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(repo.last_accessed.unsigned_abs())
        } else {
            SystemTime::UNIX_EPOCH
        };

        RepositoryDisplayItem {
            id: repo.id.clone(),
            name: repo.name.clone(),
            path,
            full_path,
            branch,
            remote_url,
            icon,
            is_selected: is_current,
            match_ranges: Vec::new(),
            last_accessed,
            is_pinned: false, // Simple repos don't have metadata for pinning
        }
    }

    /// Convert RepositoryInfo to RepositoryDisplayItem
    fn repository_to_display_item(
        repo: &RepositoryInfo,
        current_repo_id: Option<&str>,
    ) -> RepositoryDisplayItem {
        let icon = Self::determine_icon(repo);
        let is_current = current_repo_id.map(|id| id == repo.id).unwrap_or(false);

        // Truncate path for display (keep last 40 chars or so)
        let full_path = repo.path.to_string_lossy().to_string();
        let path = if full_path.len() > 40 {
            format!("...{}", &full_path[full_path.len() - 37..])
        } else {
            full_path.clone()
        };

        RepositoryDisplayItem {
            id: repo.id.clone(),
            name: repo.name.clone(),
            path,
            full_path,
            branch: repo.current_branch.clone(),
            remote_url: repo.remote_url.clone(),
            icon,
            is_selected: is_current,
            match_ranges: Vec::new(),
            last_accessed: repo.last_accessed,
            is_pinned: repo.get_metadata("pinned").map(|v| v == "true").unwrap_or(false),
        }
    }

    /// Determine the appropriate icon for a repository
    fn determine_icon(repo: &RepositoryInfo) -> RepositoryIcon {
        // Check if pinned first
        if repo.get_metadata("pinned").map(|v| v == "true").unwrap_or(false) {
            return RepositoryIcon::Pinned;
        }

        // Check state
        match repo.state {
            ah_core::RepositoryState::Healthy => {
                if repo.remote_url.is_some() {
                    RepositoryIcon::Remote
                } else {
                    RepositoryIcon::Local
                }
            }
            ah_core::RepositoryState::Dirty => RepositoryIcon::Dirty,
            ah_core::RepositoryState::Inaccessible => RepositoryIcon::Inaccessible,
            ah_core::RepositoryState::Unknown => RepositoryIcon::Unknown,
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

    /// Apply the current filter to the repository list
    fn apply_filter(&mut self) {
        if self.search_query.is_empty() {
            // No filter - show all
            self.filtered_repositories = self.all_repositories.clone();
            // Clear any match ranges
            for item in &mut self.filtered_repositories {
                item.match_ranges.clear();
            }
        } else {
            let query_lower = self.search_query.to_lowercase();

            self.filtered_repositories = self
                .all_repositories
                .iter()
                .filter_map(|item| {
                    // Check for match in name, path, or URL
                    let name_match = Self::fuzzy_match(&item.name, &query_lower);
                    let path_match = Self::fuzzy_match(&item.path, &query_lower);
                    let url_match = item
                        .remote_url
                        .as_ref()
                        .and_then(|url| Self::fuzzy_match(url, &query_lower));

                    // Take the best match
                    let best_match = [name_match, path_match, url_match]
                        .into_iter()
                        .flatten()
                        .max_by_key(|(score, _)| *score);

                    best_match.map(|(_, ranges)| {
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
            RepositorySortOrder::RecentFirst => {
                // Pinned first, then by last accessed
                self.filtered_repositories.sort_by(|a, b| match (a.is_pinned, b.is_pinned) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => b.last_accessed.cmp(&a.last_accessed),
                });
            }
            RepositorySortOrder::Alphabetical => {
                self.filtered_repositories.sort_by(|a, b| match (a.is_pinned, b.is_pinned) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                });
            }
            RepositorySortOrder::ByPath => {
                self.filtered_repositories.sort_by(|a, b| match (a.is_pinned, b.is_pinned) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => a.full_path.cmp(&b.full_path),
                });
            }
            RepositorySortOrder::ByRelevance => {
                // Sort by match score when searching
                // For now, items with more match ranges come first
                self.filtered_repositories.sort_by(|a, b| match (a.is_pinned, b.is_pinned) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => {
                        let a_score: usize = a.match_ranges.iter().map(|(s, e)| e - s).sum();
                        let b_score: usize = b.match_ranges.iter().map(|(s, e)| e - s).sum();
                        b_score.cmp(&a_score)
                    }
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
        if self.selected_index < self.filtered_repositories.len().saturating_sub(1) {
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
        self.selected_index = self.filtered_repositories.len().saturating_sub(1);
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
            (self.selected_index + jump).min(self.filtered_repositories.len().saturating_sub(1));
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

    /// Get the currently selected repository item (if any)
    pub fn get_selected(&self) -> Option<&RepositoryDisplayItem> {
        self.filtered_repositories.get(self.selected_index)
    }

    /// Get the ID of the currently selected repository (if any)
    pub fn get_selected_id(&self) -> Option<&str> {
        self.get_selected().map(|item| item.id.as_str())
    }

    /// Get items visible in the current viewport for rendering
    pub fn get_visible_items(&self) -> &[RepositoryDisplayItem] {
        let start = self.scroll_offset;
        let end = (self.scroll_offset + self.visible_count).min(self.filtered_repositories.len());
        &self.filtered_repositories[start..end]
    }

    /// Toggle pinned state for the selected repository
    pub fn toggle_pin_selected(&mut self) -> Option<String> {
        if let Some(item) = self.filtered_repositories.get_mut(self.selected_index) {
            item.is_pinned = !item.is_pinned;
            let id = item.id.clone();

            // Also update in all_repositories
            if let Some(all_item) = self.all_repositories.iter_mut().find(|r| r.id == id) {
                all_item.is_pinned = item.is_pinned;
            }

            // Re-sort to reflect pin change
            self.apply_sort();

            return Some(id);
        }
        None
    }

    /// Check if there are any repositories
    pub fn is_empty(&self) -> bool {
        self.all_repositories.is_empty()
    }

    /// Get the total count of all repositories
    pub fn total_count(&self) -> usize {
        self.all_repositories.len()
    }

    /// Get the count of filtered repositories
    pub fn filtered_count(&self) -> usize {
        self.filtered_repositories.len()
    }

    /// Set the visible count (called by view when terminal size changes)
    pub fn set_visible_count(&mut self, count: usize) {
        self.visible_count = count;
        self.ensure_visible();
    }

    /// Update repositories list (e.g., after refresh)
    pub fn update_repositories(&mut self, repos: Vec<RepositoryInfo>) {
        let current_selected_id = self.get_selected_id().map(String::from);

        self.all_repositories = repos
            .into_iter()
            .map(|repo| {
                Self::repository_to_display_item(&repo, self.current_repository_id.as_deref())
            })
            .collect();

        self.apply_filter();
        self.apply_sort();

        // Try to restore selection
        if let Some(id) = current_selected_id {
            if let Some(pos) = self.filtered_repositories.iter().position(|r| r.id == id) {
                self.selected_index = pos;
            }
        }
        self.ensure_visible();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_item(id: &str, name: &str, pinned: bool) -> RepositoryDisplayItem {
        RepositoryDisplayItem {
            id: id.to_string(),
            name: name.to_string(),
            path: format!("/path/to/{}", name),
            full_path: format!("/home/user/repos/{}", name),
            branch: Some("main".to_string()),
            remote_url: Some(format!("https://github.com/test/{}.git", name)),
            icon: RepositoryIcon::Local,
            is_selected: false,
            match_ranges: Vec::new(),
            last_accessed: SystemTime::now(),
            is_pinned: pinned,
        }
    }

    #[test]
    fn test_new_view_model() {
        let vm = RepositorySelectorViewModel::new();
        assert!(vm.search_query.is_empty());
        assert!(vm.all_repositories.is_empty());
        assert_eq!(vm.selected_index, 0);
    }

    #[test]
    fn test_fuzzy_match_exact() {
        let result = RepositorySelectorViewModel::fuzzy_match("hello world", "world");
        assert!(result.is_some());
        let (score, ranges) = result.unwrap();
        assert!(score >= 100); // Exact match scores high
        assert_eq!(ranges, vec![(6, 11)]);
    }

    #[test]
    fn test_fuzzy_match_partial() {
        let result = RepositorySelectorViewModel::fuzzy_match("hello", "hlo");
        assert!(result.is_some());
        let (score, ranges) = result.unwrap();
        assert!(score > 0);
        assert!(!ranges.is_empty());
    }

    #[test]
    fn test_fuzzy_match_no_match() {
        let result = RepositorySelectorViewModel::fuzzy_match("hello", "xyz");
        assert!(result.is_none());
    }

    #[test]
    fn test_navigation() {
        let mut vm = RepositorySelectorViewModel::new();
        vm.all_repositories = vec![
            make_test_item("1", "repo1", false),
            make_test_item("2", "repo2", false),
            make_test_item("3", "repo3", false),
        ];
        vm.filtered_repositories = vm.all_repositories.clone();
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
        let mut vm = RepositorySelectorViewModel::new();
        vm.all_repositories = vec![
            make_test_item("1", "my-project", false),
            make_test_item("2", "another-repo", false),
            make_test_item("3", "project-two", false),
        ];
        vm.filtered_repositories = vm.all_repositories.clone();

        vm.set_search_query("project");
        assert_eq!(vm.filtered_count(), 2); // "my-project" and "project-two"

        vm.clear_search();
        assert_eq!(vm.filtered_count(), 3);
    }

    #[test]
    fn test_pinned_sort_priority() {
        let mut vm = RepositorySelectorViewModel::new();
        vm.all_repositories = vec![
            make_test_item("1", "aaa", false),
            make_test_item("2", "bbb", true), // pinned
            make_test_item("3", "ccc", false),
        ];
        vm.filtered_repositories = vm.all_repositories.clone();
        vm.sort_order = RepositorySortOrder::Alphabetical;
        vm.apply_sort();

        // Pinned should be first
        assert_eq!(vm.filtered_repositories[0].id, "2");
    }

    #[test]
    fn test_icon_display() {
        assert_eq!(RepositoryIcon::Local.as_char(), '📁');
        assert_eq!(RepositoryIcon::Remote.as_char(), '🌐');
        assert_eq!(RepositoryIcon::Local.as_ascii(), 'L');
    }

    #[test]
    fn test_get_visible_items() {
        let mut vm = RepositorySelectorViewModel::new();
        vm.all_repositories = (0..20)
            .map(|i| make_test_item(&i.to_string(), &format!("repo{}", i), false))
            .collect();
        vm.filtered_repositories = vm.all_repositories.clone();
        vm.visible_count = 5;
        vm.scroll_offset = 3;

        let visible = vm.get_visible_items();
        assert_eq!(visible.len(), 5);
        assert_eq!(visible[0].id, "3");
        assert_eq!(visible[4].id, "7");
    }
}
