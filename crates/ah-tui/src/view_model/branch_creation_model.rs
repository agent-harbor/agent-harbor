// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch Creation Dialog ViewModel
//!
//! This module provides the view model for the branch creation dialog,
//! part of the multi-repository support feature (Phase 4.5: Branch Management).
//!
//! ## Features
//!
//! - Branch name input with real-time validation
//! - Base branch selection dropdown
//! - Checkout after creation toggle
//! - Error and warning display
//!
//! ## Architecture
//!
//! The branch creation dialog uses the same MVVM pattern as other TUI components:
//! - `BranchCreationViewModel`: Input state, validation, and creation workflow
//! - Integration with `VcsRepo` for branch creation operations

use crate::view_model::branch_selector_model::BranchDisplayItem;

/// Branch name validation result
#[derive(Debug, Clone, PartialEq)]
pub enum BranchNameValidation {
    /// Branch name is valid and available
    Valid,
    /// Branch name is empty
    Empty,
    /// Branch name contains invalid characters
    InvalidCharacters(String),
    /// Branch name already exists
    AlreadyExists,
    /// Branch name matches a protected pattern
    ProtectedPattern(String),
}

impl BranchNameValidation {
    /// Returns true if the validation passed
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid)
    }

    /// Get an error message for display
    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Valid => None,
            Self::Empty => Some("Branch name cannot be empty"),
            Self::InvalidCharacters(msg) => Some(msg),
            Self::AlreadyExists => Some("Branch already exists"),
            Self::ProtectedPattern(msg) => Some(msg),
        }
    }

    /// Get a warning message (non-blocking) for display
    pub fn warning_message(&self) -> Option<&str> {
        match self {
            Self::ProtectedPattern(msg) => Some(msg),
            _ => None,
        }
    }
}

/// Focus state for the branch creation dialog
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BranchCreationFocus {
    /// Branch name input field
    #[default]
    BranchName,
    /// Base branch selector
    BaseBranch,
    /// Checkout after creation toggle
    CheckoutToggle,
    /// Create button
    CreateButton,
    /// Cancel button
    CancelButton,
}

impl BranchCreationFocus {
    /// Move focus to the next field
    pub fn next(self) -> Self {
        match self {
            Self::BranchName => Self::BaseBranch,
            Self::BaseBranch => Self::CheckoutToggle,
            Self::CheckoutToggle => Self::CreateButton,
            Self::CreateButton => Self::CancelButton,
            Self::CancelButton => Self::BranchName,
        }
    }

    /// Move focus to the previous field
    pub fn prev(self) -> Self {
        match self {
            Self::BranchName => Self::CancelButton,
            Self::BaseBranch => Self::BranchName,
            Self::CheckoutToggle => Self::BaseBranch,
            Self::CreateButton => Self::CheckoutToggle,
            Self::CancelButton => Self::CreateButton,
        }
    }
}

/// View model for the branch creation dialog
#[derive(Debug, Clone)]
pub struct BranchCreationViewModel {
    /// Current branch name input
    pub branch_name: String,

    /// Cursor position within the branch name input
    pub cursor_position: usize,

    /// Current validation state of the branch name
    pub validation: BranchNameValidation,

    /// Available branches for base branch selection
    pub available_branches: Vec<BranchDisplayItem>,

    /// Index of the selected base branch in available_branches
    pub base_branch_index: usize,

    /// Whether to checkout the branch after creation
    pub checkout_after_creation: bool,

    /// Current focus element in the dialog
    pub focus: BranchCreationFocus,

    /// Whether the dialog is in a loading/creating state
    pub is_creating: bool,

    /// Error message from branch creation attempt
    pub creation_error: Option<String>,

    /// Repository path for branch operations
    pub repository_path: String,

    /// Repository ID for updating the draft card
    pub repository_id: Option<String>,

    /// Current branch name (for default base branch selection)
    pub current_branch_name: Option<String>,

    /// List of existing branch names (for duplicate detection)
    pub existing_branch_names: Vec<String>,

    /// Protected branch patterns (e.g., "main", "master", "develop")
    pub protected_patterns: Vec<String>,
}

impl Default for BranchCreationViewModel {
    fn default() -> Self {
        Self {
            branch_name: String::new(),
            cursor_position: 0,
            validation: BranchNameValidation::Empty,
            available_branches: Vec::new(),
            base_branch_index: 0,
            checkout_after_creation: true,
            focus: BranchCreationFocus::default(),
            is_creating: false,
            creation_error: None,
            repository_path: String::new(),
            repository_id: None,
            current_branch_name: None,
            existing_branch_names: Vec::new(),
            protected_patterns: vec![
                "main".to_string(),
                "master".to_string(),
                "develop".to_string(),
                "release".to_string(),
            ],
        }
    }
}

impl BranchCreationViewModel {
    /// Create a new branch creation view model
    pub fn new(
        available_branches: Vec<BranchDisplayItem>,
        repository_path: String,
        repository_id: Option<String>,
        current_branch_name: Option<String>,
    ) -> Self {
        // Extract branch names for duplicate detection
        let existing_branch_names: Vec<String> =
            available_branches.iter().map(|b| b.name.clone()).collect();

        // Find the index of the current branch to use as default base
        let base_branch_index = if let Some(ref current) = current_branch_name {
            available_branches.iter().position(|b| &b.name == current).unwrap_or(0)
        } else {
            // Try to find main or master as default
            available_branches.iter().position(|b| b.is_default).unwrap_or(0)
        };

        Self {
            available_branches,
            base_branch_index,
            repository_path,
            repository_id,
            current_branch_name,
            existing_branch_names,
            ..Default::default()
        }
    }

    /// Get the selected base branch name
    pub fn selected_base_branch(&self) -> Option<&str> {
        self.available_branches.get(self.base_branch_index).map(|b| b.name.as_str())
    }

    /// Get the title for the dialog
    pub fn get_title(&self) -> String {
        "Create New Branch".to_string()
    }

    /// Set the branch name and validate
    pub fn set_branch_name(&mut self, name: &str) {
        self.branch_name = name.to_string();
        self.cursor_position = self.branch_name.len();
        self.validate_branch_name();
    }

    /// Insert a character at the cursor position.
    ///
    /// `cursor_position` is always a byte offset aligned to a char boundary.
    /// After insertion, cursor advances by the byte length of the inserted char.
    pub fn insert_char(&mut self, ch: char) {
        if self.cursor_position <= self.branch_name.len()
            && self.branch_name.is_char_boundary(self.cursor_position)
        {
            self.branch_name.insert(self.cursor_position, ch);
            self.cursor_position += ch.len_utf8();
            self.validate_branch_name();
        }
    }

    /// Delete the character before the cursor (backspace).
    ///
    /// Finds the previous char boundary and removes the character there.
    pub fn delete_char_backward(&mut self) {
        if self.cursor_position > 0 {
            // Find the byte offset of the previous character.
            let prev = self.branch_name[..self.cursor_position]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.branch_name.remove(prev);
            self.cursor_position = prev;
            self.validate_branch_name();
        }
    }

    /// Delete the character at the cursor position (delete).
    pub fn delete_char_forward(&mut self) {
        if self.cursor_position < self.branch_name.len()
            && self.branch_name.is_char_boundary(self.cursor_position)
        {
            self.branch_name.remove(self.cursor_position);
            self.validate_branch_name();
        }
    }

    /// Move cursor to the beginning of the input
    pub fn move_cursor_to_start(&mut self) {
        self.cursor_position = 0;
    }

    /// Move cursor to the end of the input
    pub fn move_cursor_to_end(&mut self) {
        self.cursor_position = self.branch_name.len();
    }

    /// Move cursor one character forward (to the next char boundary).
    pub fn move_cursor_forward(&mut self) {
        if self.cursor_position < self.branch_name.len() {
            // Find the next char boundary after the current position.
            let next = self.branch_name[self.cursor_position..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| self.cursor_position + i)
                .unwrap_or(self.branch_name.len());
            self.cursor_position = next;
        }
    }

    /// Move cursor one character backward (to the previous char boundary).
    pub fn move_cursor_backward(&mut self) {
        if self.cursor_position > 0 {
            let prev = self.branch_name[..self.cursor_position]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.cursor_position = prev;
        }
    }

    /// Move cursor forward one word.
    ///
    /// Uses char_indices to navigate by character while tracking byte offsets.
    pub fn move_cursor_forward_word(&mut self) {
        let remaining = &self.branch_name[self.cursor_position..];

        // Skip current word characters.
        let mut chars = remaining.char_indices();
        let mut byte_offset = 0;
        for (i, ch) in chars.by_ref() {
            if !Self::is_word_char(ch) {
                byte_offset = i;
                break;
            }
            byte_offset = i + ch.len_utf8();
        }

        // Skip whitespace/separators.
        let rest = &remaining[byte_offset..];
        for (i, ch) in rest.char_indices() {
            if Self::is_word_char(ch) {
                byte_offset += i;
                self.cursor_position += byte_offset;
                return;
            }
        }

        // Reached end of string.
        self.cursor_position = self.branch_name.len();
    }

    /// Move cursor backward one word.
    ///
    /// Uses char_indices to navigate by character while tracking byte offsets.
    pub fn move_cursor_backward_word(&mut self) {
        if self.cursor_position == 0 {
            return;
        }

        let before = &self.branch_name[..self.cursor_position];
        let chars: Vec<(usize, char)> = before.char_indices().collect();

        if chars.is_empty() {
            return;
        }

        let mut idx = chars.len() - 1;

        // Skip whitespace/separators backwards.
        while idx > 0 && !Self::is_word_char(chars[idx].1) {
            idx -= 1;
        }
        // Skip word characters backwards.
        while idx > 0 && Self::is_word_char(chars[idx - 1].1) {
            idx -= 1;
        }

        self.cursor_position = chars[idx].0;
    }

    /// Delete the word before the cursor (Ctrl+W).
    ///
    /// Uses byte offsets consistently for both cursor tracking and string slicing.
    pub fn delete_word_backward(&mut self) {
        if self.cursor_position == 0 {
            return;
        }

        let before = &self.branch_name[..self.cursor_position];
        let chars: Vec<(usize, char)> = before.char_indices().collect();

        if chars.is_empty() {
            return;
        }

        let mut idx = chars.len() - 1;

        // Skip whitespace/separators backwards.
        while idx > 0 && !Self::is_word_char(chars[idx].1) {
            idx -= 1;
        }
        // Skip word characters backwards.
        while idx > 0 && Self::is_word_char(chars[idx - 1].1) {
            idx -= 1;
        }

        let new_byte_pos = chars[idx].0;

        // Remove characters from new_byte_pos to cursor_position.
        if new_byte_pos < self.cursor_position {
            let before_str = &self.branch_name[..new_byte_pos];
            let after_str = &self.branch_name[self.cursor_position..];
            self.branch_name = format!("{}{}", before_str, after_str);
            self.cursor_position = new_byte_pos;
            self.validate_branch_name();
        }
    }

    /// Clear the branch name (Ctrl+U)
    pub fn clear_branch_name(&mut self) {
        self.branch_name.clear();
        self.cursor_position = 0;
        self.validate_branch_name();
    }

    /// Check if a character is a word character
    fn is_word_char(ch: char) -> bool {
        ch.is_alphanumeric() || ch == '_' || ch == '-'
    }

    /// Validate the current branch name
    pub fn validate_branch_name(&mut self) {
        self.validation = self.validate_name(&self.branch_name);
    }

    /// Validate a branch name and return the validation result
    fn validate_name(&self, name: &str) -> BranchNameValidation {
        // Check for empty name
        if name.is_empty() {
            return BranchNameValidation::Empty;
        }

        // Check for invalid characters
        // Git branch names: alphanumeric, dots, underscores, hyphens, forward slashes
        // But cannot start with . or -, cannot end with .lock, cannot contain .. or ~
        if !Self::is_valid_branch_name_chars(name) {
            return BranchNameValidation::InvalidCharacters(
                "Branch name can only contain letters, numbers, ., _, -, /".to_string(),
            );
        }

        // Check for git-specific invalid patterns
        if let Some(error) = Self::check_git_name_rules(name) {
            return BranchNameValidation::InvalidCharacters(error);
        }

        // Check if branch already exists
        if self.existing_branch_names.iter().any(|b| b == name) {
            return BranchNameValidation::AlreadyExists;
        }

        // Check for protected patterns (warning, not blocking)
        for pattern in &self.protected_patterns {
            if name == pattern {
                return BranchNameValidation::ProtectedPattern(format!(
                    "Warning: '{}' is typically a protected branch",
                    pattern
                ));
            }
        }

        BranchNameValidation::Valid
    }

    /// Check if the branch name contains only valid characters
    fn is_valid_branch_name_chars(name: &str) -> bool {
        // Allow alphanumeric, dots, underscores, hyphens, and forward slashes
        name.chars()
            .all(|c| c.is_alphanumeric() || c == '.' || c == '_' || c == '-' || c == '/')
    }

    /// Check git-specific naming rules
    fn check_git_name_rules(name: &str) -> Option<String> {
        // Cannot start with a dot
        if name.starts_with('.') {
            return Some("Cannot start with '.'".to_string());
        }

        // Cannot start with a hyphen
        if name.starts_with('-') {
            return Some("Cannot start with '-'".to_string());
        }

        // Cannot end with .lock
        if name.ends_with(".lock") {
            return Some("Cannot end with '.lock'".to_string());
        }

        // Cannot contain ..
        if name.contains("..") {
            return Some("Cannot contain '..'".to_string());
        }

        // Cannot contain @{
        if name.contains("@{") {
            return Some("Cannot contain '@{'".to_string());
        }

        // Cannot contain backslash
        if name.contains('\\') {
            return Some("Cannot contain backslash".to_string());
        }

        // Cannot contain space
        if name.contains(' ') {
            return Some("Cannot contain spaces".to_string());
        }

        // Cannot contain ~
        if name.contains('~') {
            return Some("Cannot contain '~'".to_string());
        }

        // Cannot contain ^
        if name.contains('^') {
            return Some("Cannot contain '^'".to_string());
        }

        // Cannot contain :
        if name.contains(':') {
            return Some("Cannot contain ':'".to_string());
        }

        // Cannot end with /
        if name.ends_with('/') {
            return Some("Cannot end with '/'".to_string());
        }

        // Cannot have consecutive slashes
        if name.contains("//") {
            return Some("Cannot contain consecutive '/'".to_string());
        }

        None
    }

    /// Move to the next focus element
    pub fn focus_next(&mut self) {
        self.focus = self.focus.next();
    }

    /// Move to the previous focus element
    pub fn focus_prev(&mut self) {
        self.focus = self.focus.prev();
    }

    /// Select the next base branch
    pub fn select_next_base_branch(&mut self) {
        if !self.available_branches.is_empty() {
            self.base_branch_index = (self.base_branch_index + 1) % self.available_branches.len();
        }
    }

    /// Select the previous base branch
    pub fn select_prev_base_branch(&mut self) {
        if !self.available_branches.is_empty() {
            if self.base_branch_index == 0 {
                self.base_branch_index = self.available_branches.len() - 1;
            } else {
                self.base_branch_index -= 1;
            }
        }
    }

    /// Toggle the checkout after creation option
    pub fn toggle_checkout(&mut self) {
        self.checkout_after_creation = !self.checkout_after_creation;
    }

    /// Check if the Create button should be enabled
    pub fn can_create(&self) -> bool {
        // Can create if validation is Valid or ProtectedPattern (warning only)
        // and not currently creating
        !self.is_creating
            && (self.validation.is_valid()
                || matches!(self.validation, BranchNameValidation::ProtectedPattern(_)))
    }

    /// Set the creating state
    pub fn set_creating(&mut self, creating: bool) {
        self.is_creating = creating;
        if creating {
            self.creation_error = None;
        }
    }

    /// Set a creation error
    pub fn set_error(&mut self, error: String) {
        self.is_creating = false;
        self.creation_error = Some(error);
    }

    /// Clear the creation error
    pub fn clear_error(&mut self) {
        self.creation_error = None;
    }

    /// Get the branch creation parameters
    pub fn get_creation_params(&self) -> Option<BranchCreationParams> {
        if !self.can_create() {
            return None;
        }

        Some(BranchCreationParams {
            branch_name: self.branch_name.clone(),
            base_branch: self.selected_base_branch().map(String::from),
            checkout: self.checkout_after_creation,
            repository_path: self.repository_path.clone(),
        })
    }
}

/// Parameters for branch creation
#[derive(Debug, Clone)]
pub struct BranchCreationParams {
    /// Name of the new branch to create
    pub branch_name: String,

    /// Base branch to create from (None = current HEAD)
    pub base_branch: Option<String>,

    /// Whether to checkout the branch after creation
    pub checkout: bool,

    /// Path to the repository
    pub repository_path: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_branch_name_validation_empty() {
        let vm = BranchCreationViewModel::default();
        assert!(matches!(vm.validation, BranchNameValidation::Empty));
    }

    #[test]
    fn test_branch_name_validation_valid() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("feature-new-thing");
        assert!(vm.validation.is_valid());
    }

    #[test]
    fn test_branch_name_validation_with_slash() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("feature/new-thing");
        assert!(vm.validation.is_valid());
    }

    #[test]
    fn test_branch_name_validation_invalid_space() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("feature new");
        assert!(matches!(
            vm.validation,
            BranchNameValidation::InvalidCharacters(_)
        ));
    }

    #[test]
    fn test_branch_name_validation_invalid_dot_start() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name(".hidden");
        assert!(matches!(
            vm.validation,
            BranchNameValidation::InvalidCharacters(_)
        ));
    }

    #[test]
    fn test_branch_name_validation_invalid_double_dot() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("feature..thing");
        assert!(matches!(
            vm.validation,
            BranchNameValidation::InvalidCharacters(_)
        ));
    }

    #[test]
    fn test_branch_name_validation_already_exists() {
        let mut vm = BranchCreationViewModel {
            existing_branch_names: vec!["main".to_string(), "develop".to_string()],
            ..Default::default()
        };
        vm.set_branch_name("main");
        assert!(matches!(vm.validation, BranchNameValidation::AlreadyExists));
    }

    #[test]
    fn test_branch_name_validation_protected_pattern() {
        let mut vm = BranchCreationViewModel::default();
        // Note: main is in protected_patterns but NOT in existing_branch_names
        // So it should trigger ProtectedPattern (warning)
        vm.set_branch_name("main");
        // In default, main is both protected and typically exists
        // Let's use a fresh instance where it's protected but doesn't exist
        vm.existing_branch_names.clear();
        vm.validate_branch_name();
        assert!(matches!(
            vm.validation,
            BranchNameValidation::ProtectedPattern(_)
        ));
    }

    #[test]
    fn test_focus_navigation() {
        let mut vm = BranchCreationViewModel::default();
        assert_eq!(vm.focus, BranchCreationFocus::BranchName);

        vm.focus_next();
        assert_eq!(vm.focus, BranchCreationFocus::BaseBranch);

        vm.focus_next();
        assert_eq!(vm.focus, BranchCreationFocus::CheckoutToggle);

        vm.focus_prev();
        assert_eq!(vm.focus, BranchCreationFocus::BaseBranch);
    }

    #[test]
    fn test_cursor_movement() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("feature-test");

        assert_eq!(vm.cursor_position, 12);

        vm.move_cursor_to_start();
        assert_eq!(vm.cursor_position, 0);

        vm.move_cursor_forward();
        assert_eq!(vm.cursor_position, 1);

        vm.move_cursor_to_end();
        assert_eq!(vm.cursor_position, 12);
    }

    #[test]
    fn test_insert_and_delete() {
        let mut vm = BranchCreationViewModel::default();
        vm.insert_char('t');
        vm.insert_char('e');
        vm.insert_char('s');
        vm.insert_char('t');

        assert_eq!(vm.branch_name, "test");
        assert_eq!(vm.cursor_position, 4);

        vm.delete_char_backward();
        assert_eq!(vm.branch_name, "tes");
        assert_eq!(vm.cursor_position, 3);

        vm.move_cursor_to_start();
        vm.delete_char_forward();
        assert_eq!(vm.branch_name, "es");
    }

    #[test]
    fn test_base_branch_selection() {
        let branches = vec![
            BranchDisplayItem {
                name: "main".to_string(),
                is_current: false,
                is_default: true,
                is_protected: true,
                icon: crate::view_model::BranchIcon::Default,
                state: crate::view_model::BranchState::Active,
                ahead_behind: None,
                ahead_count: None,
                behind_count: None,
                is_remote: false,
                remote: None,
                tip_commit_time: None,
                tip_commit_message: None,
                match_ranges: Vec::new(),
            },
            BranchDisplayItem {
                name: "develop".to_string(),
                is_current: true,
                is_default: false,
                is_protected: false,
                icon: crate::view_model::BranchIcon::Active,
                state: crate::view_model::BranchState::Active,
                ahead_behind: None,
                ahead_count: None,
                behind_count: None,
                is_remote: false,
                remote: None,
                tip_commit_time: None,
                tip_commit_message: None,
                match_ranges: Vec::new(),
            },
        ];

        let vm = BranchCreationViewModel::new(
            branches,
            "/path/to/repo".to_string(),
            None,
            Some("develop".to_string()),
        );

        // Should select "develop" as base since it's the current branch
        assert_eq!(vm.base_branch_index, 1);
        assert_eq!(vm.selected_base_branch(), Some("develop"));
    }

    #[test]
    fn test_checkout_toggle() {
        let mut vm = BranchCreationViewModel::default();
        assert!(vm.checkout_after_creation);

        vm.toggle_checkout();
        assert!(!vm.checkout_after_creation);

        vm.toggle_checkout();
        assert!(vm.checkout_after_creation);
    }

    #[test]
    fn test_can_create() {
        let mut vm = BranchCreationViewModel::default();

        // Empty name - cannot create
        assert!(!vm.can_create());

        // Valid name - can create
        vm.set_branch_name("feature-new");
        assert!(vm.can_create());

        // While creating - cannot create
        vm.set_creating(true);
        assert!(!vm.can_create());

        // After error - can create again
        vm.set_error("Some error".to_string());
        assert!(vm.can_create());
    }

    // ═══════════════════════════════════════════════════════════════════
    // Regression: Unicode / multi-byte cursor navigation (DS-234)
    //
    // Before the fix, cursor_position was incremented/decremented by 1
    // byte, which can land in the middle of a multi-byte UTF-8 char.
    // String::insert() then panics at a non-char-boundary offset.
    // ═══════════════════════════════════════════════════════════════════

    #[test]
    fn test_unicode_insert_multi_byte_no_panic() {
        let mut vm = BranchCreationViewModel::default();
        // Greek iota with perispomeni: ῖ = U+1FD6 = 3 bytes in UTF-8 (0xE1 0xBF 0x96)
        vm.insert_char('a');
        vm.insert_char('ῖ'); // 3-byte char
        vm.insert_char('b');
        assert_eq!(vm.branch_name, "aῖb");
        assert_eq!(vm.cursor_position, 1 + 3 + 1); // 'a'(1) + 'ῖ'(3) + 'b'(1) = 5
    }

    #[test]
    fn test_unicode_cursor_forward_backward() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("aῖb"); // byte offsets: a=0, ῖ=1..3, b=4

        // Cursor is at end (5).
        assert_eq!(vm.cursor_position, 5);

        vm.move_cursor_backward(); // → before 'b' = byte 4
        assert_eq!(vm.cursor_position, 4);

        vm.move_cursor_backward(); // → before 'ῖ' = byte 1
        assert_eq!(vm.cursor_position, 1);

        vm.move_cursor_backward(); // → before 'a' = byte 0
        assert_eq!(vm.cursor_position, 0);

        vm.move_cursor_forward(); // → after 'a' = byte 1
        assert_eq!(vm.cursor_position, 1);

        vm.move_cursor_forward(); // → after 'ῖ' = byte 4
        assert_eq!(vm.cursor_position, 4);
    }

    #[test]
    fn test_unicode_delete_backward_multi_byte() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("aῖb");
        // cursor at end (5)

        vm.delete_char_backward(); // removes 'b' → "aῖ"
        assert_eq!(vm.branch_name, "aῖ");
        assert_eq!(vm.cursor_position, 4);

        vm.delete_char_backward(); // removes 'ῖ' (3-byte) → "a"
        assert_eq!(vm.branch_name, "a");
        assert_eq!(vm.cursor_position, 1);
    }

    #[test]
    fn test_unicode_delete_forward_multi_byte() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("aῖb");
        vm.move_cursor_to_start();

        vm.delete_char_forward(); // removes 'a' → "ῖb"
        assert_eq!(vm.branch_name, "ῖb");
        assert_eq!(vm.cursor_position, 0);

        vm.delete_char_forward(); // removes 'ῖ' (3-byte) → "b"
        assert_eq!(vm.branch_name, "b");
        assert_eq!(vm.cursor_position, 0);
    }

    #[test]
    fn test_unicode_word_movement() {
        let mut vm = BranchCreationViewModel::default();
        // "aaῖ-bbb" — word boundary at '-'. Byte offsets: a=0, a=1, ῖ=2..4, -=5, b=6, b=7, b=8
        vm.set_branch_name("aaῖ/bbb"); // use '/' (valid branch char, non-word)

        vm.move_cursor_to_start();
        vm.move_cursor_forward_word(); // should skip "aaῖ" then "/" → land at 'b' = byte 6
        assert_eq!(vm.cursor_position, 6);

        vm.move_cursor_backward_word(); // should go back to start of "aaῖ" = byte 0
        assert_eq!(vm.cursor_position, 0);
    }

    #[test]
    fn test_unicode_delete_word_backward() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("aaῖ/bbb");
        // cursor at end = byte 9

        vm.delete_word_backward(); // delete "bbb" → "aaῖ/"
        assert_eq!(vm.branch_name, "aaῖ/");
        assert_eq!(vm.cursor_position, 6);

        vm.delete_word_backward(); // delete "/" then "aaῖ" → depends on behavior
        // Actually: skip non-word '/' then skip word "aaῖ" → delete "aaῖ/"
        // But we're at pos 6, before is "aaῖ/", chars are [(0,'a'),(1,'a'),(2,'ῖ'),(5,'/')]
        // idx=3 ('/'), not word → skip to idx=2 ('ῖ'), word → skip back while word → stop at idx=0
        // So chars[0].0 = 0, delete from byte 0 to byte 6 → ""
        assert_eq!(vm.branch_name, "");
        assert_eq!(vm.cursor_position, 0);
    }

    #[test]
    fn test_unicode_insert_at_middle_of_multi_byte_string() {
        let mut vm = BranchCreationViewModel::default();
        vm.set_branch_name("ῖῖ"); // Two 3-byte chars: bytes 0..2, 3..5
        // cursor at end = byte 6

        vm.move_cursor_backward(); // → byte 3 (before second ῖ)
        assert_eq!(vm.cursor_position, 3);

        vm.insert_char('x'); // Insert 'x' between the two ῖ chars
        assert_eq!(vm.branch_name, "ῖxῖ");
        assert_eq!(vm.cursor_position, 4); // 3 + 1 ('x')
    }

    #[test]
    fn test_unicode_emoji_4byte_chars() {
        let mut vm = BranchCreationViewModel::default();
        // Note: emoji are invalid branch name chars, but cursor ops should still not panic
        // even on invalid content. We test cursor ops only, not validation.
        vm.branch_name = "a🎉b".to_string(); // 🎉 = 4 bytes
        vm.cursor_position = vm.branch_name.len(); // 1 + 4 + 1 = 6

        vm.move_cursor_backward(); // → byte 5
        assert_eq!(vm.cursor_position, 5);

        vm.move_cursor_backward(); // → byte 1 (before 🎉)
        assert_eq!(vm.cursor_position, 1);

        vm.move_cursor_forward(); // → byte 5 (after 🎉)
        assert_eq!(vm.cursor_position, 5);

        // Delete the emoji backward
        vm.delete_char_backward(); // removes 🎉 → "ab"
        assert_eq!(vm.branch_name, "ab");
        assert_eq!(vm.cursor_position, 1);
    }

    #[test]
    fn test_unicode_mixed_width_stress() {
        let mut vm = BranchCreationViewModel::default();
        // Mix of 1-byte, 2-byte, and 3-byte chars
        // é = U+00E9 = 2 bytes, ñ = U+00F1 = 2 bytes, ü = U+00FC = 2 bytes
        vm.branch_name = "aéñü".to_string();
        vm.cursor_position = vm.branch_name.len(); // 1 + 2 + 2 + 2 = 7

        // Navigate backward through each char
        vm.move_cursor_backward(); // before ü → byte 5
        assert_eq!(vm.cursor_position, 5);
        vm.move_cursor_backward(); // before ñ → byte 3
        assert_eq!(vm.cursor_position, 3);
        vm.move_cursor_backward(); // before é → byte 1
        assert_eq!(vm.cursor_position, 1);
        vm.move_cursor_backward(); // before a → byte 0
        assert_eq!(vm.cursor_position, 0);

        // Forward to the end
        vm.move_cursor_forward(); // after a → byte 1
        vm.move_cursor_forward(); // after é → byte 3
        vm.move_cursor_forward(); // after ñ → byte 5
        vm.move_cursor_forward(); // after ü → byte 7
        assert_eq!(vm.cursor_position, 7);

        // One more forward should be no-op
        vm.move_cursor_forward();
        assert_eq!(vm.cursor_position, 7);
    }

    #[test]
    fn test_creation_params() {
        let branches = vec![BranchDisplayItem {
            name: "main".to_string(),
            is_current: false,
            is_default: true,
            is_protected: true,
            icon: crate::view_model::BranchIcon::Default,
            state: crate::view_model::BranchState::Active,
            ahead_behind: None,
            ahead_count: None,
            behind_count: None,
            is_remote: false,
            remote: None,
            tip_commit_time: None,
            tip_commit_message: None,
            match_ranges: Vec::new(),
        }];

        let mut vm = BranchCreationViewModel::new(
            branches,
            "/path/to/repo".to_string(),
            Some("repo-123".to_string()),
            None,
        );

        vm.set_branch_name("feature-test");

        let params = vm.get_creation_params().expect("Should have params");
        assert_eq!(params.branch_name, "feature-test");
        assert_eq!(params.base_branch, Some("main".to_string()));
        assert!(params.checkout);
        assert_eq!(params.repository_path, "/path/to/repo");
    }
}
