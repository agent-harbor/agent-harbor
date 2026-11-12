// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The repository dialog as an instance of the picker
//!
//! This module is what the repository dialog of the task entry adds to the
//! [picker](crate::view_model::picker) (`specs/TUI-PRD.md`, "Picker Dialog" and
//! `specs/Task-Entry-TUI-PRD.md` §6.3.1): its items, its match fields, its
//! default order and how its rows look. The filter, the highlight, the keys, the
//! mouse and the drawing are the picker's.
//!
//! - **Items**: the available repositories, one row each, with a state icon and
//!   the repository's branch.
//! - **Match fields**: name, path and remote URL.
//! - **Default order**: pinned repositories first, then [`RepositorySortOrder`]
//!   (most recently used first by default).
//! - **Choosing**: the item's id is the repository's id; the dashboard sets the
//!   draft's repository from it.

use ah_core::RepositoryInfo;
use ah_domain_types::Repository;
use ratatui::style::Color;
use std::time::SystemTime;

use super::picker::{PickerItem, PickerOptions, PickerSegment, PickerViewModel};

/// A repository as the dialog presents it, before it becomes a picker item.
#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryDisplayItem {
    /// Unique repository identifier
    pub id: String,

    /// Human-readable display name
    pub name: String,

    /// Repository path (may be truncated for display)
    pub path: String,

    /// Full path for tooltips and for matching
    pub full_path: String,

    /// Current branch name (if available)
    pub branch: Option<String>,

    /// Remote URL (if available)
    pub remote_url: Option<String>,

    /// Icon to display based on repository type and state
    pub icon: RepositoryIcon,

    /// Whether this is the draft's current repository
    pub is_selected: bool,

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

    /// The colour of the icon: it carries the repository's state.
    pub fn color(&self) -> Color {
        match self {
            Self::Local => Color::Green,
            Self::Remote => Color::Blue,
            Self::Dirty => Color::Yellow,
            Self::Inaccessible => Color::Red,
            Self::Pinned => Color::Magenta,
            Self::Unknown => Color::Gray,
        }
    }
}

/// The default order of the repository dialog (pinned repositories always lead).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepositorySortOrder {
    /// Sort by last accessed time (most recent first)
    #[default]
    RecentFirst,
    /// Sort alphabetically by name
    Alphabetical,
    /// Sort by path
    ByPath,
}

/// Longest path the dialog shows before it keeps only the tail.
const DISPLAY_PATH_MAX: usize = 40;

/// The path as the row would show it: long paths keep their last characters.
fn display_path(full_path: &str) -> String {
    if full_path.chars().count() > DISPLAY_PATH_MAX {
        let tail: String = full_path
            .chars()
            .rev()
            .take(DISPLAY_PATH_MAX - 3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("...{tail}")
    } else {
        full_path.to_string()
    }
}

/// Convert a simple [`Repository`] (what `RepositoriesEnumerator` returns).
pub fn display_item_from_repository(
    repo: &Repository,
    current_repo_id: Option<&str>,
) -> RepositoryDisplayItem {
    // A repository with a remote URL is shown as a remote one.
    let icon = if repo.url.is_empty() {
        RepositoryIcon::Local
    } else {
        RepositoryIcon::Remote
    };
    // Convert last_accessed from a unix timestamp to SystemTime.
    let last_accessed = if repo.last_accessed > 0 {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(repo.last_accessed.unsigned_abs())
    } else {
        SystemTime::UNIX_EPOCH
    };
    RepositoryDisplayItem {
        id: repo.id.clone(),
        name: repo.name.clone(),
        path: display_path(&repo.path),
        full_path: repo.path.clone(),
        branch: (!repo.default_branch.is_empty()).then(|| repo.default_branch.clone()),
        remote_url: (!repo.url.is_empty()).then(|| repo.url.clone()),
        icon,
        is_selected: current_repo_id == Some(repo.id.as_str()),
        last_accessed,
        // Simple repositories carry no metadata to pin by.
        is_pinned: false,
    }
}

/// Convert a [`RepositoryInfo`] (the registry's full record).
pub fn display_item_from_info(
    repo: &RepositoryInfo,
    current_repo_id: Option<&str>,
) -> RepositoryDisplayItem {
    let is_pinned = repo.get_metadata("pinned").map(|v| v == "true").unwrap_or(false);
    let icon = if is_pinned {
        RepositoryIcon::Pinned
    } else {
        match repo.state {
            ah_core::RepositoryState::Healthy if repo.remote_url.is_some() => {
                RepositoryIcon::Remote
            }
            ah_core::RepositoryState::Healthy => RepositoryIcon::Local,
            ah_core::RepositoryState::Dirty => RepositoryIcon::Dirty,
            ah_core::RepositoryState::Inaccessible => RepositoryIcon::Inaccessible,
            ah_core::RepositoryState::Unknown => RepositoryIcon::Unknown,
        }
    };
    let full_path = repo.path.to_string_lossy().to_string();
    RepositoryDisplayItem {
        id: repo.id.clone(),
        name: repo.name.clone(),
        path: display_path(&full_path),
        full_path,
        branch: repo.current_branch.clone(),
        remote_url: repo.remote_url.clone(),
        icon,
        is_selected: current_repo_id == Some(repo.id.as_str()),
        last_accessed: repo.last_accessed,
        is_pinned,
    }
}

/// Put the repositories into the dialog's default order: pinned first, then by
/// `order`.
pub fn sort_repositories(items: &mut [RepositoryDisplayItem], order: RepositorySortOrder) {
    items.sort_by(|a, b| {
        // `false < true`, so compare reversed to lead with the pinned ones.
        b.is_pinned.cmp(&a.is_pinned).then_with(|| match order {
            RepositorySortOrder::RecentFirst => b.last_accessed.cmp(&a.last_accessed),
            RepositorySortOrder::Alphabetical => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            RepositorySortOrder::ByPath => a.full_path.cmp(&b.full_path),
        })
    });
}

/// The picker item of a repository: the id is the repository's, the match
/// fields are its name, path and remote URL, and the row is its state icon, its
/// name and its branch.
pub fn repository_picker_item(repo: &RepositoryDisplayItem) -> PickerItem {
    let mut fields = vec![repo.name.clone(), repo.full_path.clone()];
    fields.extend(repo.remote_url.clone());
    let mut item = PickerItem::new(repo.id.clone(), repo.name.clone())
        .with_match_fields(fields)
        .with_leading(PickerSegment::colored(
            repo.icon.as_char().to_string(),
            repo.icon.color(),
        ));
    if let Some(branch) = &repo.branch {
        item = item.with_trailing(PickerSegment::muted(format!(" ({branch})")));
    }
    if repo.is_pinned {
        item = item.pinned();
    }
    item
}

/// The options of the repository dialog.
pub fn repository_picker_options() -> PickerOptions {
    PickerOptions {
        placeholder: "Type to search repositories...".to_string(),
        loading_text: "Loading repositories...".to_string(),
        empty_text: "No repositories in catalog.".to_string(),
        no_match_text: "No repositories match your search.".to_string(),
        ..PickerOptions::new("Select Repository")
    }
}

/// The repository dialog over `items`, in the default order given by `order`.
pub fn repository_picker(
    mut items: Vec<RepositoryDisplayItem>,
    order: RepositorySortOrder,
) -> PickerViewModel {
    sort_repositories(&mut items, order);
    PickerViewModel::new(
        repository_picker_options(),
        items.iter().map(repository_picker_item).collect(),
    )
}

/// The repository dialog over simple repositories, as the dashboard loads them.
pub fn repository_picker_from_repositories(
    repos: &[Repository],
    current_repo_id: Option<&str>,
) -> PickerViewModel {
    repository_picker(
        repos
            .iter()
            .map(|repo| display_item_from_repository(repo, current_repo_id))
            .collect(),
        RepositorySortOrder::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_model::picker::PickerInput;
    use std::time::Duration;

    fn repo(id: &str, name: &str, accessed: i64) -> Repository {
        Repository {
            id: id.to_string(),
            name: name.to_string(),
            path: format!("/home/user/repos/{name}"),
            url: format!("https://github.com/test/{name}.git"),
            default_branch: "main".to_string(),
            last_accessed: accessed,
        }
    }

    #[test]
    fn default_order_is_most_recently_used_first() {
        let picker = repository_picker_from_repositories(
            &[
                repo("1", "old", 10),
                repo("2", "new", 30),
                repo("3", "mid", 20),
            ],
            None,
        );
        let order: Vec<&str> = picker.visible_items().map(|i| i.id.as_str()).collect();
        assert_eq!(order, vec!["2", "3", "1"]);
    }

    #[test]
    fn pinned_repositories_lead_every_order() {
        let mut items: Vec<RepositoryDisplayItem> = ["aaa", "bbb", "ccc"]
            .iter()
            .map(|n| display_item_from_repository(&repo(n, n, 0), None))
            .collect();
        items[1].is_pinned = true;
        sort_repositories(&mut items, RepositorySortOrder::Alphabetical);
        assert_eq!(items[0].id, "bbb");
        sort_repositories(&mut items, RepositorySortOrder::ByPath);
        assert_eq!(items[0].id, "bbb");
        assert_eq!(items[1].id, "aaa");
    }

    #[test]
    fn match_fields_are_name_path_and_remote_url() {
        let picker = repository_picker_from_repositories(&[repo("1", "tracker", 0)], None);
        let item = &picker.items()[0];
        assert_eq!(
            item.match_fields,
            vec![
                "tracker".to_string(),
                "/home/user/repos/tracker".to_string(),
                "https://github.com/test/tracker.git".to_string()
            ]
        );
        assert_eq!(item.label, "tracker");
    }

    #[test]
    fn a_repository_is_found_by_its_path_or_url() {
        let mut picker = repository_picker_from_repositories(
            &[repo("1", "tracker", 0), repo("2", "other", 0)],
            None,
        );
        picker.set_filter("home/user/repos/oth");
        assert_eq!(picker.highlighted_item().unwrap().id, "2");
        picker.set_filter("github.com/test/track");
        assert_eq!(picker.highlighted_item().unwrap().id, "1");
        assert_eq!(picker.rows().len(), 1);
    }

    #[test]
    fn typing_goes_through_the_picker() {
        let mut picker = repository_picker_from_repositories(
            &[
                repo("1", "my-project", 0),
                repo("2", "another-repo", 0),
                repo("3", "project-two", 0),
            ],
            None,
        );
        for c in "project".chars() {
            picker.handle(PickerInput::Char(c));
        }
        assert_eq!(picker.rows().len(), 2);
        picker.handle(PickerInput::ClearFilter);
        assert_eq!(picker.rows().len(), 3);
    }

    #[test]
    fn icons_have_glyphs_and_colours() {
        assert_eq!(RepositoryIcon::Local.as_char(), '📁');
        assert_eq!(RepositoryIcon::Remote.as_char(), '🌐');
        assert_eq!(RepositoryIcon::Local.as_ascii(), 'L');
        assert_eq!(RepositoryIcon::Dirty.color(), Color::Yellow);
    }

    #[test]
    fn long_paths_keep_their_tail_on_char_boundaries() {
        let long = format!("/{}/é/end", "d".repeat(60));
        let shown = display_path(&long);
        assert!(shown.starts_with("..."));
        assert!(shown.ends_with("/é/end"));
        assert_eq!(shown.chars().count(), DISPLAY_PATH_MAX);
        assert_eq!(display_path("/short"), "/short");
    }

    #[test]
    fn last_accessed_zero_is_the_epoch() {
        let item = display_item_from_repository(&repo("1", "r", 0), None);
        assert_eq!(item.last_accessed, SystemTime::UNIX_EPOCH);
        let item = display_item_from_repository(&repo("1", "r", 5), Some("1"));
        assert_eq!(
            item.last_accessed,
            SystemTime::UNIX_EPOCH + Duration::from_secs(5)
        );
        assert!(item.is_selected);
    }
}
