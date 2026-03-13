// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Acceptance test reporting utilities.
//!
//! This module provides types for generating acceptance test reports
//! that summarize the status of all criteria.

use crate::criteria::{AcceptanceCriterion, AcceptanceResult, AcceptanceStatus, CriterionCategory};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

/// Summary of results for a single category.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriteriaSummary {
    /// Category name.
    pub category: CriterionCategory,

    /// Number of criteria that passed.
    pub passed: usize,

    /// Number of criteria that failed.
    pub failed: usize,

    /// Number of criteria that were skipped.
    pub skipped: usize,

    /// Number of criteria not yet tested.
    pub not_tested: usize,
}

impl CriteriaSummary {
    /// Creates a new summary from results.
    pub fn from_results(category: CriterionCategory, results: &[AcceptanceResult]) -> Self {
        let mut passed = 0;
        let mut failed = 0;
        let mut skipped = 0;

        for result in results {
            match result.status {
                AcceptanceStatus::Passed => passed += 1,
                AcceptanceStatus::Failed => failed += 1,
                AcceptanceStatus::Skipped => skipped += 1,
                AcceptanceStatus::NotTested => {}
            }
        }

        let total_criteria = AcceptanceCriterion::all_in_category(category).len();
        let tested = passed + failed + skipped;
        let not_tested = total_criteria.saturating_sub(tested);

        Self {
            category,
            passed,
            failed,
            skipped,
            not_tested,
        }
    }

    /// Returns true if all criteria in this category passed (or were skipped).
    pub fn all_passing(&self) -> bool {
        self.failed == 0 && self.not_tested == 0
    }

    /// Returns the total number of criteria in this category.
    pub fn total(&self) -> usize {
        self.passed + self.failed + self.skipped + self.not_tested
    }
}

impl std::fmt::Display for CriteriaSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status = if self.all_passing() { "PASS" } else { "FAIL" };

        write!(
            f,
            "{}: {} ({} passed, {} failed, {} skipped, {} not tested)",
            self.category, status, self.passed, self.failed, self.skipped, self.not_tested
        )
    }
}

/// Complete acceptance test report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptanceReport {
    /// Title of the report.
    pub title: String,

    /// Timestamp when the report was generated.
    pub timestamp: String,

    /// Platform the tests ran on.
    pub platform: String,

    /// Total duration of all tests.
    pub total_duration: Duration,

    /// Results organized by criterion.
    pub results: HashMap<AcceptanceCriterion, AcceptanceResult>,

    /// Summaries by category.
    pub category_summaries: Vec<CriteriaSummary>,

    /// Overall pass/fail status.
    pub overall_passed: bool,
}

impl AcceptanceReport {
    /// Creates a new report from test results.
    pub fn new(results: Vec<AcceptanceResult>) -> Self {
        let mut results_map = HashMap::new();
        let mut total_duration = Duration::ZERO;

        for result in &results {
            total_duration += result.duration;
            results_map.insert(result.criterion, result.clone());
        }

        // Build category summaries
        let category_summaries: Vec<_> = CriterionCategory::all()
            .into_iter()
            .map(|cat| {
                let cat_results: Vec<_> =
                    results.iter().filter(|r| r.criterion.category() == cat).cloned().collect();
                CriteriaSummary::from_results(cat, &cat_results)
            })
            .collect();

        let overall_passed = category_summaries.iter().all(|s| s.all_passing());

        Self {
            title: "Anti-Halting v1 Acceptance Report".to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            platform: detect_platform(),
            total_duration,
            results: results_map,
            category_summaries,
            overall_passed,
        }
    }

    /// Returns the number of passing criteria.
    pub fn passed_count(&self) -> usize {
        self.results.values().filter(|r| r.status == AcceptanceStatus::Passed).count()
    }

    /// Returns the number of failing criteria.
    pub fn failed_count(&self) -> usize {
        self.results.values().filter(|r| r.status == AcceptanceStatus::Failed).count()
    }

    /// Returns the number of skipped criteria.
    pub fn skipped_count(&self) -> usize {
        self.results.values().filter(|r| r.status == AcceptanceStatus::Skipped).count()
    }

    /// Generates a text report for console output.
    pub fn to_text(&self) -> String {
        let mut output = String::new();

        // Header
        output.push_str(&format!("{}\n", "=".repeat(80)));
        output.push_str(&format!("{}\n", self.title));
        output.push_str(&format!("{}\n", "=".repeat(80)));
        output.push('\n');
        output.push_str(&format!("Platform: {}\n", self.platform));
        output.push_str(&format!("Timestamp: {}\n", self.timestamp));
        output.push_str(&format!(
            "Duration: {:.2}s\n",
            self.total_duration.as_secs_f64()
        ));
        output.push('\n');

        // Overall status
        let overall_status = if self.overall_passed {
            "PASSED"
        } else {
            "FAILED"
        };
        output.push_str(&format!(
            "Overall Status: {} ({} passed, {} failed, {} skipped)\n",
            overall_status,
            self.passed_count(),
            self.failed_count(),
            self.skipped_count()
        ));
        output.push('\n');

        // Category summaries
        output.push_str(&format!("{}\n", "-".repeat(80)));
        output.push_str("Category Summary\n");
        output.push_str(&format!("{}\n", "-".repeat(80)));
        for summary in &self.category_summaries {
            output.push_str(&format!("  {}\n", summary));
        }
        output.push('\n');

        // Detailed results by category
        for category in CriterionCategory::all() {
            output.push_str(&format!("{}\n", "-".repeat(80)));
            output.push_str(&format!("{}\n", category.name()));
            output.push_str(&format!("{}\n", "-".repeat(80)));

            for criterion in AcceptanceCriterion::all_in_category(category) {
                if let Some(result) = self.results.get(&criterion) {
                    let status_str = format!("[{}]", result.status);
                    output.push_str(&format!(
                        "  {} {} {}\n",
                        criterion.code(),
                        status_str,
                        criterion.description()
                    ));

                    if !result.message.is_empty() {
                        output.push_str(&format!("      Message: {}\n", result.message));
                    }

                    if let Some(ref error) = result.error {
                        output.push_str(&format!("      Error: {}\n", error));
                    }

                    for detail in &result.details {
                        output.push_str(&format!("      - {}\n", detail));
                    }
                } else {
                    output.push_str(&format!(
                        "  {} [NOT_TESTED] {}\n",
                        criterion.code(),
                        criterion.description()
                    ));
                }
            }
            output.push('\n');
        }

        // Footer
        output.push_str(&format!("{}\n", "=".repeat(80)));
        output.push_str(&format!(
            "v1 Acceptance Gate: {}\n",
            if self.overall_passed {
                "OPEN (safe to enable)"
            } else {
                "BLOCKED"
            }
        ));
        output.push_str(&format!("{}\n", "=".repeat(80)));

        output
    }

    /// Generates a JSON report for programmatic consumption.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Detects the current platform.
fn detect_platform() -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    #[cfg(target_os = "linux")]
    let extra = {
        // Try to get kernel version
        std::fs::read_to_string("/proc/version")
            .ok()
            .and_then(|v| v.split_whitespace().nth(2).map(String::from))
            .unwrap_or_else(|| "unknown".to_string())
    };

    #[cfg(not(target_os = "linux"))]
    let extra = "".to_string();

    if extra.is_empty() {
        format!("{}-{}", os, arch)
    } else {
        format!("{}-{} ({})", os, arch, extra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_criteria_summary_from_results() {
        let results = vec![
            AcceptanceResult::passed(
                AcceptanceCriterion::SecretRedaction,
                Duration::from_secs(1),
                "Passed",
            ),
            AcceptanceResult::failed(
                AcceptanceCriterion::SequenceNumbering,
                Duration::from_secs(1),
                "Failed",
                "Error",
            ),
        ];

        let summary = CriteriaSummary::from_results(CriterionCategory::Integration, &results);

        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert!(!summary.all_passing());
    }

    #[test]
    fn test_report_overall_status() {
        let results = vec![AcceptanceResult::passed(
            AcceptanceCriterion::SecretRedaction,
            Duration::from_secs(1),
            "Passed",
        )];

        let report = AcceptanceReport::new(results);

        assert_eq!(report.passed_count(), 1);
        assert_eq!(report.failed_count(), 0);
    }

    #[test]
    fn test_report_to_text() {
        let results = vec![AcceptanceResult::passed(
            AcceptanceCriterion::SecretRedaction,
            Duration::from_secs(1),
            "All secrets redacted",
        )];

        let report = AcceptanceReport::new(results);
        let text = report.to_text();

        assert!(text.contains("Anti-Halting v1 Acceptance Report"));
        assert!(text.contains("IN-2"));
        assert!(text.contains("PASSED"));
    }
}
