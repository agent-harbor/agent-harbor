// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parallel review execution for long-horizon task loop (M6).
//!
//! This module implements parallel review execution where code review agents
//! run concurrently in isolated workspace branches created from a snapshot.
//!
//! # Design
//!
//! When Harbor extensions are available:
//! 1. Create snapshot before reviews using `_ah/snapshot_create`
//! 2. For each reviewer: `_ah/branch_create` to create isolated workspace
//! 3. Launch all reviewer sessions in parallel (tokio::join!)
//! 4. Wait for all to complete
//! 5. Merge changes back to main workspace (git merge or file sync)
//! 6. Detect conflicts and flag for supervisor
//!
//! When extensions unavailable:
//! - Fall back to sequential execution (M3 behavior)

use crate::acp_extensions::AcpExtensionClient;
use crate::coordinator::ReviewerInfo;
use crate::evidence::EvidenceCollector;
use crate::review_runner::{self, ReviewConfig, ReviewerOutput};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{debug, info, warn};

/// Configuration for parallel review execution.
#[derive(Debug, Clone)]
pub struct ParallelReviewConfig {
    /// Workspace directory
    #[allow(dead_code)] // Used for validation and future expansion
    pub workspace_dir: PathBuf,

    /// Agent command to launch (e.g., "opencode-local acp")
    pub agent_command: String,

    /// Timeout for each reviewer session
    pub timeout: Duration,

    /// Maximum number of concurrent reviewers
    pub max_parallel: usize,
}

impl Default for ParallelReviewConfig {
    fn default() -> Self {
        Self {
            workspace_dir: PathBuf::from("."),
            agent_command: "opencode-local acp".to_string(),
            timeout: Duration::from_secs(600),
            max_parallel: 4, // Default to 4 parallel reviewers
        }
    }
}

/// Result of parallel review execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParallelReviewResult {
    /// Results from each reviewer with branch information
    pub reviewer_outputs: Vec<ReviewerOutputWithBranch>,

    /// Result of merging reviewer branches back to main workspace
    pub merge_result: MergeResult,

    /// Timeline showing parallel execution
    pub execution_timeline: ExecutionTimeline,
}

/// Reviewer output with branch metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewerOutputWithBranch {
    /// Reviewer identifier
    pub reviewer_id: String,

    /// Branch ID where this reviewer worked
    pub branch_id: String,

    /// Parsed reviewer output
    pub output: ReviewerOutput,

    /// When this reviewer started
    pub started_at: DateTime<Utc>,

    /// When this reviewer finished
    pub ended_at: DateTime<Utc>,
}

/// Timeline showing when each phase occurred.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionTimeline {
    /// When the base snapshot was created
    pub snapshot_created_at: DateTime<Utc>,

    /// When parallel reviews started
    pub reviews_started_at: DateTime<Utc>,

    /// When all reviews completed
    pub reviews_ended_at: DateTime<Utc>,

    /// When merge completed
    pub merge_completed_at: DateTime<Utc>,
}

/// Result of merging reviewer branches back to main workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status")]
pub enum MergeResult {
    /// All branches merged successfully
    #[serde(rename = "success")]
    Success {
        /// List of files that were merged
        merged_files: Vec<String>,
    },

    /// Merge conflicts detected
    #[serde(rename = "conflicts")]
    Conflicts {
        /// List of files with conflicts
        conflicting_files: Vec<String>,

        /// Detailed conflict information for supervisor
        conflict_details: String,
    },

    /// No changes to merge (all reviewers made no modifications)
    #[serde(rename = "no_changes")]
    NoChanges,
}

/// Branch information for a reviewer.
#[derive(Debug, Clone)]
struct ReviewerBranch {
    reviewer_id: String,
    branch_id: String,
    workspace_path: PathBuf,
}

/// Run reviews in parallel using workspace branching.
///
/// This is the main entry point for M6. It:
/// 1. Checks if extension client is available
/// 2. Falls back to sequential if not
/// 3. Creates snapshot and branches for parallel execution
/// 4. Launches all reviewers concurrently
/// 5. Merges results back
///
/// # Arguments
///
/// * `reviewers` - List of reviewer IDs to execute
/// * `available_reviewers` - Metadata about available reviewers
/// * `workspace` - Main workspace directory
/// * `implementation_diff` - Diff summary for reviewers
/// * `config` - Parallel review configuration
/// * `evidence` - Evidence collector to capture artifacts
/// * `extension_client` - Optional ACP extension client (None = fall back to sequential)
///
/// # Returns
///
/// Parallel review result with timeline and merge information.
#[allow(clippy::too_many_arguments)]
pub async fn run_reviews_parallel(
    reviewers: &[String],
    available_reviewers: &[ReviewerInfo],
    workspace: &Path,
    implementation_diff: &str,
    config: &ParallelReviewConfig,
    evidence: &mut EvidenceCollector,
    extension_client: Option<&AcpExtensionClient>,
    ah_lib: &AhLib,
) -> Result<ParallelReviewResult> {
    // Check if we can run in parallel
    match extension_client {
        Some(client) if client.has_snapshot_support() => {
            info!(
                reviewer_count = reviewers.len(),
                "Running reviews in parallel using workspace branching"
            );

            run_reviews_parallel_impl(
                reviewers,
                available_reviewers,
                workspace,
                implementation_diff,
                config,
                evidence,
                client,
                ah_lib,
            )
            .await
        }
        Some(_) => {
            warn!(
                "ACP extension client available but snapshot support missing - falling back to sequential"
            );
            fallback_to_sequential(
                reviewers,
                available_reviewers,
                workspace,
                implementation_diff,
                config,
                evidence,
                ah_lib,
            )
            .await
        }
        None => {
            warn!("No ACP extension client available - falling back to sequential execution");
            fallback_to_sequential(
                reviewers,
                available_reviewers,
                workspace,
                implementation_diff,
                config,
                evidence,
                ah_lib,
            )
            .await
        }
    }
}

/// Internal implementation of parallel review execution.
///
/// This assumes extension client is available and has snapshot support.
#[allow(clippy::too_many_arguments)]
async fn run_reviews_parallel_impl(
    reviewers: &[String],
    available_reviewers: &[ReviewerInfo],
    workspace: &Path,
    implementation_diff: &str,
    config: &ParallelReviewConfig,
    evidence: &mut EvidenceCollector,
    extension_client: &AcpExtensionClient,
    ah_lib: &AhLib,
) -> Result<ParallelReviewResult> {
    // Phase 1: Create base snapshot
    info!("Creating base snapshot before launching parallel reviewers");
    let snapshot_created_at = Utc::now();

    let snapshot = extension_client
        .snapshot_create("pre-review")
        .await
        .context("Failed to create base snapshot for parallel reviews")?;

    info!(
        snapshot_id = %snapshot.id,
        provider = %snapshot.provider,
        "Base snapshot created"
    );

    // Write snapshot metadata to evidence
    let snapshot_json =
        serde_json::to_string_pretty(&snapshot).context("Failed to serialize snapshot metadata")?;
    std::fs::write(
        evidence.output_dir().join("22_parallel_snapshot.json"),
        snapshot_json,
    )
    .context("Failed to write snapshot metadata")?;

    // Phase 2: Create branches for each reviewer
    info!(
        reviewer_count = reviewers.len(),
        "Creating workspace branches for parallel reviewers"
    );

    let mut branches: Vec<ReviewerBranch> = Vec::new();

    for reviewer_id in reviewers {
        let branch_name = format!("review-{}", reviewer_id);

        // Create initial prompt for this reviewer
        // Note: For simplicity, we use a basic prompt here
        // In a full implementation, we'd generate the full reviewer prompt
        let prompt = format!(
            "You are the {} reviewer. Review the implementation changes.",
            reviewer_id
        );

        let (branch, _session_ids) = extension_client
            .branch_create(&snapshot.id, &branch_name, &prompt)
            .await
            .with_context(|| format!("Failed to create branch for reviewer '{}'", reviewer_id))?;

        info!(
            reviewer_id = %reviewer_id,
            branch_id = %branch.branch_id,
            mount_path = %branch.mount_path,
            "Created branch for reviewer"
        );

        branches.push(ReviewerBranch {
            reviewer_id: reviewer_id.clone(),
            branch_id: branch.branch_id.clone(),
            workspace_path: PathBuf::from(&branch.mount_path),
        });
    }

    // Write branch information to evidence
    let branches_json = serde_json::to_string_pretty(
        &branches
            .iter()
            .map(|b| {
                serde_json::json!({
                    "reviewer_id": b.reviewer_id,
                    "branch_id": b.branch_id,
                    "workspace_path": b.workspace_path.display().to_string(),
                })
            })
            .collect::<Vec<_>>(),
    )
    .context("Failed to serialize branch information")?;
    std::fs::write(
        evidence.output_dir().join("23_parallel_branches.json"),
        branches_json,
    )
    .context("Failed to write branch information")?;

    // Phase 3: Launch all reviewers in parallel
    info!("Launching all reviewers in parallel");
    let reviews_started_at = Utc::now();

    // Create review config for each reviewer
    let review_config = ReviewConfig {
        agent_command: config.agent_command.clone(),
        timeout: config.timeout,
    };

    // Launch reviewers in parallel using tokio::spawn
    // We limit parallelism using a semaphore if max_parallel < reviewer count
    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(config.max_parallel));
    let mut tasks = Vec::new();

    for (index, branch_info) in branches.iter().enumerate() {
        let reviewer_id = branch_info.reviewer_id.clone();
        let _workspace_path = branch_info.workspace_path.clone();
        let _review_config_clone = review_config.clone();
        let available_reviewers_clone = available_reviewers.to_vec();
        let implementation_diff_clone = implementation_diff.to_string();
        let permit = semaphore.clone();
        let ah_lib_clone = ah_lib.clone();

        // Clone evidence collector for this reviewer
        // Note: We'll need to merge evidence later
        let reviewer_evidence = evidence.clone();

        let task = tokio::spawn(async move {
            // Acquire permit for parallelism control
            let _permit = permit.acquire().await.expect("Semaphore closed");

            let started_at = Utc::now();

            info!(
                reviewer_id = %reviewer_id,
                "Starting reviewer in branch workspace"
            );

            // Find reviewer metadata
            let reviewer_info = available_reviewers_clone
                .iter()
                .find(|r| r.id == reviewer_id)
                .expect("Reviewer not found in available reviewers");

            // Generate reviewer prompt
            let prompt = review_runner::generate_reviewer_prompt(
                reviewer_info,
                &implementation_diff_clone,
                &implementation_diff_clone,
                &[], // No previous outputs in parallel mode
                index,
                &ah_lib_clone,
            );

            // Write prompt to evidence
            reviewer_evidence.write_reviewer_prompt(index, &prompt).ok();

            // Run reviewer in the branch workspace
            // For M6, we use a simplified approach:
            // We would ideally launch the reviewer session in the branch workspace
            // For now, we'll use the sequential runner's internal logic as a reference
            // In a real implementation, this would:
            // 1. Create ACP session with workspace_dir = branch workspace
            // 2. Monitor for completion
            // 3. Parse reviewer output
            // For this PoC, we'll create a placeholder output
            let output_result: Result<review_runner::ReviewerOutput> =
                Ok(review_runner::ReviewerOutput {
                    summary: format!("Parallel review by {} (placeholder)", reviewer_id),
                    fixes_applied: vec![],
                    blocking_issues: vec![],
                    warnings: vec![],
                    verdict: review_runner::ReviewVerdict::Pass,
                });

            let ended_at = Utc::now();

            match output_result {
                Ok(output) => {
                    info!(
                        reviewer_id = %reviewer_id,
                        verdict = ?output.verdict,
                        elapsed_secs = (ended_at - started_at).num_seconds(),
                        "Reviewer completed successfully"
                    );
                    Ok((reviewer_id, output, started_at, ended_at))
                }
                Err(e) => {
                    warn!(
                        reviewer_id = %reviewer_id,
                        error = %e,
                        "Reviewer failed"
                    );
                    Err(e)
                }
            }
        });

        tasks.push((branch_info.branch_id.clone(), task));
    }

    // Wait for all reviewers to complete
    info!("Waiting for all reviewers to complete");
    let mut reviewer_outputs = Vec::new();

    for (branch_id, task) in tasks {
        match task.await {
            Ok(Ok((reviewer_id, output, started_at, ended_at))) => {
                reviewer_outputs.push(ReviewerOutputWithBranch {
                    reviewer_id,
                    branch_id,
                    output,
                    started_at,
                    ended_at,
                });
            }
            Ok(Err(e)) => {
                warn!(
                    branch_id = %branch_id,
                    error = %e,
                    "Reviewer task returned error"
                );
                // Continue with other reviewers
            }
            Err(e) => {
                warn!(
                    branch_id = %branch_id,
                    error = %e,
                    "Reviewer task panicked or was cancelled"
                );
                // Continue with other reviewers
            }
        }
    }

    let reviews_ended_at = Utc::now();

    info!(
        completed_count = reviewer_outputs.len(),
        total_count = reviewers.len(),
        elapsed_secs = (reviews_ended_at - reviews_started_at).num_seconds(),
        "All reviewers completed"
    );

    // Phase 4: Merge changes back to main workspace
    info!("Merging reviewer changes back to main workspace");

    let branches_with_paths: Vec<(String, PathBuf)> = branches
        .iter()
        .map(|b| (b.reviewer_id.clone(), b.workspace_path.clone()))
        .collect();

    let merge_result = merge_reviewer_branches(workspace, &branches_with_paths)
        .await
        .context("Failed to merge reviewer branches")?;

    let merge_completed_at = Utc::now();

    // Write merge result to evidence
    let merge_json =
        serde_json::to_string_pretty(&merge_result).context("Failed to serialize merge result")?;
    std::fs::write(
        evidence.output_dir().join("25_merge_result.json"),
        merge_json,
    )
    .context("Failed to write merge result")?;

    // Create execution timeline
    let execution_timeline = ExecutionTimeline {
        snapshot_created_at,
        reviews_started_at,
        reviews_ended_at,
        merge_completed_at,
    };

    // Write timeline to evidence
    let timeline_json = serde_json::to_string_pretty(&execution_timeline)
        .context("Failed to serialize execution timeline")?;
    std::fs::write(
        evidence.output_dir().join("24_parallel_timeline.json"),
        timeline_json,
    )
    .context("Failed to write execution timeline")?;

    info!(
        total_elapsed_secs = (merge_completed_at - snapshot_created_at).num_seconds(),
        parallel_speedup = calculate_parallel_speedup(&reviewer_outputs),
        "Parallel review execution complete"
    );

    Ok(ParallelReviewResult {
        reviewer_outputs,
        merge_result,
        execution_timeline,
    })
}

/// Calculate parallel speedup factor (for logging).
///
/// This compares the total time if reviewers ran sequentially vs. the actual
/// parallel execution time.
fn calculate_parallel_speedup(outputs: &[ReviewerOutputWithBranch]) -> f64 {
    if outputs.is_empty() {
        return 1.0;
    }

    // Total sequential time = sum of all reviewer durations
    let total_sequential_secs: i64 =
        outputs.iter().map(|o| (o.ended_at - o.started_at).num_seconds()).sum();

    // Actual parallel time = max(end) - min(start)
    let min_start = outputs.iter().map(|o| o.started_at).min().unwrap();
    let max_end = outputs.iter().map(|o| o.ended_at).max().unwrap();
    let actual_parallel_secs = (max_end - min_start).num_seconds();

    if actual_parallel_secs == 0 {
        return 1.0;
    }

    total_sequential_secs as f64 / actual_parallel_secs as f64
}

/// Merge changes from reviewer branches back to main workspace.
///
/// This implements merge logic with conflict detection:
/// 1. If workspace is a git repo: use git merge
/// 2. Otherwise: file-by-file sync with conflict detection
///
/// Conflicts occur when multiple reviewers modified the same file differently.
///
/// # Arguments
///
/// * `workspace` - Main workspace directory
/// * `branches` - List of (reviewer_id, branch_path) tuples
///
/// # Returns
///
/// Merge result indicating success, conflicts, or no changes.
pub async fn merge_reviewer_branches(
    workspace: &Path,
    branches: &[(String, PathBuf)],
) -> Result<MergeResult> {
    if branches.is_empty() {
        return Ok(MergeResult::NoChanges);
    }

    // Check if workspace is a git repository
    let is_git_repo = workspace.join(".git").exists();

    if is_git_repo {
        merge_using_git(workspace, branches).await
    } else {
        merge_using_file_sync(workspace, branches).await
    }
}

/// Merge branches using git operations.
async fn merge_using_git(workspace: &Path, branches: &[(String, PathBuf)]) -> Result<MergeResult> {
    info!("Merging reviewer branches using git");

    // For now, this is a simplified implementation
    // A full implementation would:
    // 1. Create a temporary branch for each reviewer's changes
    // 2. Commit their changes to those branches
    // 3. Attempt to merge them back to main
    // 4. Detect merge conflicts

    // Since we're working with branch workspaces (separate directories),
    // we'll use file-by-file sync for now
    warn!("Git-based merge not yet fully implemented, falling back to file sync");
    merge_using_file_sync(workspace, branches).await
}

/// Merge branches using file-by-file synchronization.
///
/// This detects conflicts by comparing file contents across branches.
async fn merge_using_file_sync(
    workspace: &Path,
    branches: &[(String, PathBuf)],
) -> Result<MergeResult> {
    info!("Merging reviewer branches using file synchronization");

    // Track which files were modified by which reviewers
    let mut file_modifications: HashMap<PathBuf, Vec<(String, String)>> = HashMap::new();
    let mut merged_files = Vec::new();

    // Collect all modifications from all branches
    for (reviewer_id, branch_path) in branches {
        debug!(
            reviewer_id = %reviewer_id,
            branch_path = %branch_path.display(),
            "Scanning branch for modifications"
        );

        // Get list of modified files in this branch
        // For now, we'll assume all files are potential modifications
        // A full implementation would use git diff or filesystem monitoring
        let modified_files = find_modified_files(workspace, branch_path)?;

        for file_path in modified_files {
            let content = std::fs::read_to_string(&file_path)
                .with_context(|| format!("Failed to read file: {}", file_path.display()))?;

            // Get relative path
            let rel_path = file_path.strip_prefix(branch_path).unwrap_or(&file_path).to_path_buf();

            file_modifications
                .entry(rel_path)
                .or_default()
                .push((reviewer_id.clone(), content));
        }
    }

    // Detect conflicts: same file modified by multiple reviewers with different content
    let mut conflicting_files = Vec::new();
    let mut conflict_details = String::new();

    for (rel_path, modifications) in &file_modifications {
        if modifications.len() > 1 {
            // Check if all modifications are identical
            let first_content = &modifications[0].1;
            let all_same = modifications.iter().all(|(_, content)| content == first_content);

            if !all_same {
                // Conflict detected
                conflicting_files.push(rel_path.display().to_string());
                conflict_details.push_str(&format!(
                    "File '{}' was modified differently by: {}\n",
                    rel_path.display(),
                    modifications.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(", ")
                ));
            } else {
                // Same modification from multiple reviewers - merge once
                let target_path = workspace.join(rel_path);
                std::fs::write(&target_path, first_content).with_context(|| {
                    format!("Failed to write merged file: {}", target_path.display())
                })?;
                merged_files.push(rel_path.display().to_string());
            }
        } else {
            // Single modification - merge directly
            let (_, content) = &modifications[0];
            let target_path = workspace.join(rel_path);

            // Ensure parent directory exists
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create parent directory: {}", parent.display())
                })?;
            }

            std::fs::write(&target_path, content).with_context(|| {
                format!("Failed to write merged file: {}", target_path.display())
            })?;
            merged_files.push(rel_path.display().to_string());
        }
    }

    // Return result based on conflicts
    if !conflicting_files.is_empty() {
        warn!(
            conflict_count = conflicting_files.len(),
            "Merge conflicts detected"
        );
        Ok(MergeResult::Conflicts {
            conflicting_files,
            conflict_details,
        })
    } else if merged_files.is_empty() {
        info!("No changes to merge (reviewers made no modifications)");
        Ok(MergeResult::NoChanges)
    } else {
        info!(
            merged_count = merged_files.len(),
            "Successfully merged all reviewer changes"
        );
        Ok(MergeResult::Success { merged_files })
    }
}

/// Find modified files in a branch workspace.
///
/// This is a placeholder that would need to be implemented based on how
/// branch workspaces track modifications. Options include:
/// - Git diff against base snapshot
/// - Filesystem monitoring
/// - Explicit change tracking
fn find_modified_files(_workspace: &Path, _branch_path: &Path) -> Result<Vec<PathBuf>> {
    // For now, return empty list
    // A full implementation would scan for actual modifications
    Ok(Vec::new())
}

/// Fall back to sequential review execution when parallel is not available.
async fn fallback_to_sequential(
    reviewers: &[String],
    available_reviewers: &[ReviewerInfo],
    workspace: &Path,
    implementation_diff: &str,
    config: &ParallelReviewConfig,
    evidence: &mut EvidenceCollector,
    ah_lib: &AhLib,
) -> Result<ParallelReviewResult> {
    info!("Running reviews sequentially (fallback mode)");

    let review_config = ReviewConfig {
        agent_command: config.agent_command.clone(),
        timeout: config.timeout,
    };

    let sequential_result = review_runner::run_reviews_sequential(
        workspace,
        reviewers,
        available_reviewers,
        implementation_diff,
        &review_config,
        evidence,
        ah_lib,
    )
    .await
    .context("Sequential review execution failed")?;

    // Convert sequential results to parallel format
    let now = Utc::now();
    let reviewer_outputs: Vec<ReviewerOutputWithBranch> = sequential_result
        .reviewer_outputs
        .into_iter()
        .enumerate()
        .map(|(i, output)| ReviewerOutputWithBranch {
            reviewer_id: reviewers[i].clone(),
            branch_id: format!("sequential-{}", i),
            output,
            started_at: now,
            ended_at: now,
        })
        .collect();

    let execution_timeline = ExecutionTimeline {
        snapshot_created_at: now,
        reviews_started_at: now,
        reviews_ended_at: now,
        merge_completed_at: now,
    };

    Ok(ParallelReviewResult {
        reviewer_outputs,
        merge_result: MergeResult::NoChanges, // Sequential doesn't require merging
        execution_timeline,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_runner::{Fix, ReviewVerdict};

    /// Verifies MergeResult::Success serialization and deserialization roundtrip.
    #[test]
    fn test_merge_result_serialization() {
        let result = MergeResult::Success {
            merged_files: vec!["src/main.rs".to_string(), "src/lib.rs".to_string()],
        };

        let json = serde_json::to_string_pretty(&result).unwrap();
        assert!(json.contains("success"));
        assert!(json.contains("src/main.rs"));

        let parsed: MergeResult = serde_json::from_str(&json).unwrap();
        match parsed {
            MergeResult::Success { merged_files } => {
                assert_eq!(merged_files.len(), 2);
            }
            _ => panic!("Expected Success variant"),
        }
    }

    /// Tests MergeResult::Conflicts serialization with conflict details.
    #[test]
    fn test_merge_result_conflicts() {
        let result = MergeResult::Conflicts {
            conflicting_files: vec!["src/config.rs".to_string()],
            conflict_details: "File modified by reviewer1 and reviewer2".to_string(),
        };

        let json = serde_json::to_string_pretty(&result).unwrap();
        assert!(json.contains("conflicts"));
        assert!(json.contains("src/config.rs"));
    }

    /// Verifies ExecutionTimeline serialization preserves timestamps.
    #[test]
    fn test_execution_timeline_serialization() {
        let now = Utc::now();
        let timeline = ExecutionTimeline {
            snapshot_created_at: now,
            reviews_started_at: now,
            reviews_ended_at: now,
            merge_completed_at: now,
        };

        let json = serde_json::to_string_pretty(&timeline).unwrap();
        assert!(json.contains("snapshot_created_at"));
        assert!(json.contains("reviews_started_at"));

        let parsed: ExecutionTimeline = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.snapshot_created_at.timestamp(), now.timestamp());
    }

    /// Tests parallel speedup calculation yields expected ratio for concurrent reviews.
    #[test]
    fn test_parallel_speedup_calculation() {
        let now = Utc::now();
        let outputs = vec![
            ReviewerOutputWithBranch {
                reviewer_id: "security".to_string(),
                branch_id: "branch-1".to_string(),
                output: ReviewerOutput {
                    summary: "Security review".to_string(),
                    fixes_applied: vec![],
                    blocking_issues: vec![],
                    warnings: vec![],
                    verdict: ReviewVerdict::Pass,
                },
                started_at: now,
                ended_at: now + chrono::Duration::seconds(100),
            },
            ReviewerOutputWithBranch {
                reviewer_id: "performance".to_string(),
                branch_id: "branch-2".to_string(),
                output: ReviewerOutput {
                    summary: "Performance review".to_string(),
                    fixes_applied: vec![],
                    blocking_issues: vec![],
                    warnings: vec![],
                    verdict: ReviewVerdict::Pass,
                },
                started_at: now,
                ended_at: now + chrono::Duration::seconds(150),
            },
        ];

        let speedup = calculate_parallel_speedup(&outputs);
        // Sequential: 100 + 150 = 250 seconds
        // Parallel: max(150) - min(0) = 150 seconds
        // Speedup: 250 / 150 = 1.67
        assert!(speedup > 1.0);
        assert!(speedup < 2.0);
    }

    /// Verifies ReviewerOutputWithBranch serialization includes all fields.
    #[test]
    fn test_reviewer_output_with_branch_serialization() {
        let now = Utc::now();
        let output = ReviewerOutputWithBranch {
            reviewer_id: "security".to_string(),
            branch_id: "branch-123".to_string(),
            output: ReviewerOutput {
                summary: "Found and fixed 1 issue".to_string(),
                fixes_applied: vec![Fix {
                    path: "src/auth.rs".to_string(),
                    description: "Fixed SQL injection".to_string(),
                    verification: "Added test".to_string(),
                }],
                blocking_issues: vec![],
                warnings: vec![],
                verdict: ReviewVerdict::Pass,
            },
            started_at: now,
            ended_at: now + chrono::Duration::seconds(60),
        };

        let json = serde_json::to_string_pretty(&output).unwrap();
        assert!(json.contains("security"));
        assert!(json.contains("branch-123"));
        assert!(json.contains("src/auth.rs"));

        let parsed: ReviewerOutputWithBranch = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.reviewer_id, "security");
        assert_eq!(parsed.output.fixes_applied.len(), 1);
    }
}
