// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Golden snapshot testing functionality for TUI tests
//!
//! This module provides the ability to save, load, and compare golden snapshots
//! of TUI buffer content for regression testing.

use similar::{ChangeTag, TextDiff};
use std::fs;
use std::path::PathBuf;

/// Which of the two co-captured UIs a golden belongs to
/// (Session-Viewer-UI-Extensions M7 — dual-UI golden snapshot parity).
///
/// A single scenario moment produces two goldens rendered from the *same*
/// shared session state: the native vt100 [`SessionViewer`] view and the
/// structured Agent Activity view. Laying them out with a per-view filename
/// suffix (`<step>.native.golden` / `<step>.activity.golden`) keeps the two
/// captures of one moment side by side for parity review — is the richer
/// Activity UI dropping information the native terminal shows?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualView {
    /// The native vt100 SessionViewer (terminal state) view.
    Native,
    /// The structured Agent Activity timeline view.
    Activity,
}

impl DualView {
    /// The golden filename suffix for this view (`native` / `activity`).
    pub fn suffix(self) -> &'static str {
        match self {
            DualView::Native => "native",
            DualView::Activity => "activity",
        }
    }
}

/// Golden file management for golden file testing
pub struct GoldenManager {
    base_dir: PathBuf,
    update_mode: bool,
}

impl GoldenManager {
    /// Create a new golden manager
    pub fn new(update_mode: bool) -> Self {
        let base_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("ah-tui")
            .join("tests")
            .join("__goldens__");

        Self {
            base_dir,
            update_mode,
        }
    }

    /// The base `__goldens__` directory this manager writes under (for tests
    /// that assert on generated file paths).
    pub fn base_dir_for_tests(&self) -> &std::path::Path {
        &self.base_dir
    }

    /// Get the path for a golden file
    fn golden_path(&self, scenario_name: &str, step_name: &str) -> PathBuf {
        self.base_dir.join(scenario_name).join(format!("{}.golden", step_name))
    }

    /// Ensure the directory for a golden exists
    fn ensure_golden_dir(&self, scenario_name: &str) -> std::io::Result<()> {
        let dir = self.base_dir.join(scenario_name);
        fs::create_dir_all(&dir)
    }

    /// Save a golden to disk
    pub fn save_golden(
        &self,
        scenario_name: &str,
        step_name: &str,
        content: &str,
    ) -> Result<(), String> {
        self.ensure_golden_dir(scenario_name)
            .map_err(|e| format!("Failed to create golden directory: {}", e))?;

        let path = self.golden_path(scenario_name, step_name);
        fs::write(&path, content)
            .map_err(|e| format!("Failed to write golden to {}: {}", path.display(), e))?;

        Ok(())
    }

    /// Load a golden from disk
    pub fn load_golden(&self, scenario_name: &str, step_name: &str) -> Result<String, String> {
        let path = self.golden_path(scenario_name, step_name);
        fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read golden from {}: {}", path.display(), e))
    }

    /// Compare a golden with expected content
    pub fn compare_golden(
        &self,
        scenario_name: &str,
        step_name: &str,
        actual_content: &str,
    ) -> Result<(), String> {
        let path = self.golden_path(scenario_name, step_name);
        self.compare_at_path(&path, scenario_name, step_name, actual_content)
    }

    // ── M7: dual-UI parity goldens ───────────────────────────────────────

    /// The path for one view's dual-UI golden
    /// (`<scenario>/<step>.<native|activity>.golden`).
    fn dual_golden_path(&self, scenario_name: &str, step_name: &str, view: DualView) -> PathBuf {
        self.base_dir
            .join(scenario_name)
            .join(format!("{}.{}.golden", step_name, view.suffix()))
    }

    /// Save one view's dual-UI golden to disk.
    pub fn save_dual_golden(
        &self,
        scenario_name: &str,
        step_name: &str,
        view: DualView,
        content: &str,
    ) -> Result<(), String> {
        self.ensure_golden_dir(scenario_name)
            .map_err(|e| format!("Failed to create golden directory: {}", e))?;
        let path = self.dual_golden_path(scenario_name, step_name, view);
        fs::write(&path, content)
            .map_err(|e| format!("Failed to write golden to {}: {}", path.display(), e))?;
        Ok(())
    }

    /// Load one view's dual-UI golden from disk.
    pub fn load_dual_golden(
        &self,
        scenario_name: &str,
        step_name: &str,
        view: DualView,
    ) -> Result<String, String> {
        let path = self.dual_golden_path(scenario_name, step_name, view);
        fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read golden from {}: {}", path.display(), e))
    }

    /// Compare (or, in update mode, write) one view's dual-UI golden. The two
    /// views of one moment live under sibling `<step>.native.golden` and
    /// `<step>.activity.golden` files so they are reviewable side by side.
    pub fn compare_dual_golden(
        &self,
        scenario_name: &str,
        step_name: &str,
        view: DualView,
        actual_content: &str,
    ) -> Result<(), String> {
        let path = self.dual_golden_path(scenario_name, step_name, view);
        let label = format!("{}.{}", step_name, view.suffix());
        self.compare_at_path(&path, scenario_name, &label, actual_content)
    }

    /// Shared compare-or-update logic against an explicit golden path.
    fn compare_at_path(
        &self,
        path: &std::path::Path,
        scenario_name: &str,
        step_label: &str,
        actual_content: &str,
    ) -> Result<(), String> {
        // AFID-AREQ5 (specs/Activity-View-Fidelity.md): a missing golden must
        // fail under CI. Creating it there would "accept" whatever the view
        // rendered, which is how lossy output got accepted before.
        if missing_golden_is_error(
            self.update_mode,
            path.exists(),
            std::env::var_os("CI").is_some(),
        ) {
            return Err(format!(
                "Golden missing for {} -> {} at {} (CI is set, so goldens are not created; \
                 run locally, review the output against the native screen, then commit it)",
                scenario_name,
                step_label,
                path.display()
            ));
        }

        if self.update_mode || !path.exists() {
            // In update mode (or on first creation), write the golden so the
            // generated artifact is materialized for review + comparison.
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create golden directory: {}", e))?;
            }
            fs::write(path, actual_content)
                .map_err(|e| format!("Failed to write golden to {}: {}", path.display(), e))?;
            tracing::info!("✅ Wrote golden: {} -> {}", scenario_name, step_label);
            return Ok(());
        }

        let expected_content = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read golden from {}: {}", path.display(), e))?;

        // Normalize both contents for comparison
        let expected_normalized = normalize_golden(&expected_content);
        let actual_normalized = normalize_golden(actual_content);

        if expected_normalized == actual_normalized {
            Ok(())
        } else {
            // Generate a diff for better error reporting
            let diff = TextDiff::from_lines(&expected_normalized, &actual_normalized);
            let mut diff_output = String::new();

            for change in diff.iter_all_changes() {
                let sign = match change.tag() {
                    ChangeTag::Delete => "-",
                    ChangeTag::Insert => "+",
                    ChangeTag::Equal => " ",
                };
                diff_output.push_str(&format!("{}{}", sign, change));
            }

            Err(format!(
                "Golden mismatch for {} -> {}\n--- Expected\n+++ Actual\n{}",
                scenario_name, step_label, diff_output
            ))
        }
    }
}

/// Normalize golden content for stable comparisons
///
/// This removes volatile metadata and normalizes whitespace to ensure
/// goldens are stable across different environments and runs.
fn normalize_golden(content: &str) -> String {
    // Split into lines and process each line
    let normalized_lines: Vec<String> = content
        .lines()
        .filter_map(|line| {
            // Remove trailing whitespace
            let trimmed = line.trim_end();
            // Skip empty lines at the end
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .collect();

    // Remove trailing empty lines
    let mut result = normalized_lines.join("\n");

    // Ensure we end with a newline if the original did
    if content.ends_with('\n') && !result.is_empty() {
        result.push('\n');
    }

    result
}

/// Whether a golden that does not exist yet is an error instead of being
/// created: only when not updating, the file is absent and the run is CI.
fn missing_golden_is_error(update_mode: bool, exists: bool, ci: bool) -> bool {
    !update_mode && !exists && ci
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// AFID-AREQ5: CI never creates a golden, but an explicit update may.
    #[test]
    fn missing_golden_fails_in_ci_but_not_when_updating() {
        assert!(missing_golden_is_error(false, false, true));
        assert!(
            !missing_golden_is_error(true, false, true),
            "UPDATE_GOLDENS may create"
        );
        assert!(
            !missing_golden_is_error(false, true, true),
            "existing goldens are compared"
        );
        assert!(
            !missing_golden_is_error(false, false, false),
            "local runs may create"
        );
    }

    /// Verifies golden files can be saved and loaded correctly.
    #[test]
    fn test_golden_save_load() {
        let temp_dir = tempdir().unwrap();
        let manager = GoldenManager {
            base_dir: temp_dir.path().to_path_buf(),
            update_mode: false,
        };

        let content = "Test\nGolden\nContent\n";

        // Save golden
        manager.save_golden("test_scenario", "test_step", content).unwrap();

        // Load golden
        let loaded = manager.load_golden("test_scenario", "test_step").unwrap();
        assert_eq!(loaded, content);
    }

    /// Verifies golden comparison passes for matching content and fails otherwise.
    #[test]
    fn test_golden_comparison() {
        let temp_dir = tempdir().unwrap();
        let manager = GoldenManager {
            base_dir: temp_dir.path().to_path_buf(),
            update_mode: false,
        };

        let content = "Test\nGolden\nContent\n";

        // Save initial golden
        manager.save_golden("test_scenario", "test_step", content).unwrap();

        // Compare with same content - should pass
        manager.compare_golden("test_scenario", "test_step", content).unwrap();

        // Compare with different content - should fail
        let different_content = "Different\nContent\n";
        let result = manager.compare_golden("test_scenario", "test_step", different_content);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Golden mismatch"));
    }

    /// Verifies update mode overwrites golden files with new content.
    #[test]
    fn test_update_mode() {
        let temp_dir = tempdir().unwrap();
        let manager = GoldenManager {
            base_dir: temp_dir.path().to_path_buf(),
            update_mode: true,
        };

        let original_content = "Original\nContent\n";
        let updated_content = "Updated\nContent\n";

        // Save original
        manager.save_golden("test_scenario", "test_step", original_content).unwrap();

        // Update in update mode
        manager.compare_golden("test_scenario", "test_step", updated_content).unwrap();

        // Verify it was updated
        let loaded = manager.load_golden("test_scenario", "test_step").unwrap();
        assert_eq!(loaded, updated_content);
    }

    /// Verifies normalization strips trailing whitespace and blank lines.
    #[test]
    fn test_normalize_golden() {
        let input = "Line 1  \nLine 2\t\n  \nLine 3\n";
        let expected = "Line 1\nLine 2\nLine 3\n";

        let normalized = normalize_golden(input);
        assert_eq!(normalized, expected);
    }
}
