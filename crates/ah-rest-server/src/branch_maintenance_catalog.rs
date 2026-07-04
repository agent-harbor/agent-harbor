// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database-backed Layer-4 artifact catalog for branch maintenance.

use ah_domain_types::starting_point::{
    StartingPointArchitecture, StartingPointExecutionEnvironment,
};
use ah_local_db::starting_point_selection::image_backed_layer4_record;
use ah_local_db::{Database, StartingPointRecord, StartingPointStore, TenantContext};
use ah_starting_point::branch_maintenance::{
    BranchMaintenanceError, BranchMaintenanceKey, Layer4ArtifactCatalog, Layer4ArtifactSummary,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Duration;

/// Tenant-scoped catalog over the unified starting-point artifact store.
#[derive(Debug, Clone)]
pub struct DbLayer4ArtifactCatalog {
    db: Arc<Database>,
    tenant: TenantContext,
}

impl DbLayer4ArtifactCatalog {
    pub fn new(db: Arc<Database>, tenant: TenantContext) -> Self {
        Self { db, tenant }
    }

    async fn records_for_repo(
        &self,
        key: &BranchMaintenanceKey,
    ) -> Result<Vec<StartingPointRecord>, BranchMaintenanceError> {
        let store = StartingPointStore::new(self.db.pool(), &self.tenant);
        store
            .list_by_repo(&key.repo_url)
            .await
            .map_err(|error| BranchMaintenanceError::Catalog {
                repo_url: key.repo_url.clone(),
                ref_name: key.ref_name.clone(),
                message: error.to_string(),
            })
    }
}

#[async_trait]
impl Layer4ArtifactCatalog for DbLayer4ArtifactCatalog {
    async fn find_valid_artifact(
        &self,
        key: &BranchMaintenanceKey,
        resolved_source_commit: &str,
        stale_after: Duration,
        now: DateTime<Utc>,
    ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
        let stale_after = chrono::Duration::from_std(stale_after).map_err(|error| {
            BranchMaintenanceError::Catalog {
                repo_url: key.repo_url.clone(),
                ref_name: key.ref_name.clone(),
                message: format!("invalid stale_after duration: {error}"),
            }
        })?;
        let records = self.records_for_repo(key).await?;

        Ok(records
            .iter()
            .filter(|record| {
                record_matches_branch_maintenance_key(record, key, Some(resolved_source_commit))
            })
            .filter_map(layer4_summary_from_record)
            .filter(|artifact| now.signed_duration_since(artifact.created_at) <= stale_after)
            .max_by_key(|artifact| artifact.created_at))
    }

    async fn latest_valid_artifact(
        &self,
        key: &BranchMaintenanceKey,
    ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
        let records = self.records_for_repo(key).await?;

        Ok(records
            .iter()
            .filter(|record| record_matches_branch_maintenance_key(record, key, None))
            .filter_map(layer4_summary_from_record)
            .max_by_key(|artifact| artifact.created_at))
    }
}

pub(crate) fn record_matches_branch_maintenance_key(
    record: &StartingPointRecord,
    key: &BranchMaintenanceKey,
    resolved_source_commit: Option<&str>,
) -> bool {
    if !image_backed_layer4_record(record) {
        return false;
    }
    if record.artifact_kind.as_deref() != Some(key.artifact_kind.as_str()) {
        return false;
    }
    if record
        .source_ref
        .as_deref()
        .is_some_and(|source_ref| source_ref != key.ref_name.as_str())
    {
        return false;
    }
    if let Some(commit) = resolved_source_commit {
        if record.base_commit != commit && record.resolved_source_commit.as_deref() != Some(commit)
        {
            return false;
        }
    }

    let environment_matches = record
        .execution_environment_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointExecutionEnvironment>(json).ok())
        .as_ref()
        == Some(&key.environment);
    let architecture_matches = record
        .architecture_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointArchitecture>(json).ok())
        .as_ref()
        == Some(&key.architecture);

    environment_matches && architecture_matches
}

pub(crate) fn layer4_summary_from_record(
    record: &StartingPointRecord,
) -> Option<Layer4ArtifactSummary> {
    let created_at = record
        .artifact_created_at
        .as_deref()
        .and_then(|created_at| DateTime::parse_from_rfc3339(created_at).ok())
        .map(|created_at| created_at.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    Some(Layer4ArtifactSummary {
        artifact_identity: record.artifact_identity.clone()?,
        resolved_source_commit: record
            .resolved_source_commit
            .clone()
            .unwrap_or_else(|| record.base_commit.clone()),
        source_ref: record.source_ref.clone(),
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependencies::DefaultServerDependencies;
    use crate::state::default_branch_maintenance_service_with_database;
    use ah_domain_types::starting_point::{
        StartingPointArtifactKind, StartingPointExecutionEnvironmentKind,
    };
    use ah_local_db::RecordLayer4BranchStartingPointArtifactParams;
    use ah_starting_point::branch_maintenance::{
        BranchMaintenanceOutcome, BranchMaintenancePolicy, RefreshTrigger,
    };
    use anyhow::{Context, Result, ensure};
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    #[tokio::test]
    async fn default_branch_maintenance_service_with_db_reports_already_current() -> Result<()> {
        let log_path =
            test_log_path("default_branch_maintenance_service_with_db_reports_already_current")?;
        append_log(&log_path, "starting DB-backed already-current test\n")?;

        let (repo, commit) = create_git_repo(&log_path)?;
        let repo_url = repo.path().to_string_lossy().to_string();
        let db = Arc::new(Database::open_in_memory().await?);
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);
        let record = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                &repo_url,
                &commit,
                Some("refs/heads/main"),
                "oci://already-current",
            ))
            .await?;
        append_log(
            &log_path,
            &format!(
                "recorded artifact identity {:?}\n",
                record.artifact_identity.as_deref()
            ),
        )?;

        let service = default_branch_maintenance_service_with_database(Arc::clone(&db));
        let refresh = service
            .refresh(
                branch_key(&repo_url),
                BranchMaintenancePolicy::default(),
                RefreshTrigger::Manual,
            )
            .await;
        let result = refresh
            .status
            .last_result
            .as_ref()
            .context(log_context(&log_path, "refresh did not record a result"))?;

        ensure!(
            result.outcome == BranchMaintenanceOutcome::AlreadyCurrent,
            "{}",
            log_context(
                &log_path,
                &format!("expected AlreadyCurrent, got {:?}", result.outcome)
            )
        );
        ensure!(
            result.resolved_source_commit.as_deref() == Some(commit.as_str()),
            "{}",
            log_context(
                &log_path,
                &format!(
                    "expected resolved commit {}, got {:?}",
                    commit, result.resolved_source_commit
                )
            )
        );
        ensure!(
            result.artifact.as_ref().map(|artifact| artifact.artifact_identity.as_str())
                == record.artifact_identity.as_deref(),
            "{}",
            log_context(
                &log_path,
                &format!(
                    "expected artifact {:?}, got {:?}",
                    record.artifact_identity, result.artifact
                )
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn default_branch_maintenance_service_with_db_fails_closed_on_catalog_miss() -> Result<()>
    {
        let log_path = test_log_path(
            "default_branch_maintenance_service_with_db_fails_closed_on_catalog_miss",
        )?;
        append_log(&log_path, "starting DB-backed miss test\n")?;

        let (repo, commit) = create_git_repo(&log_path)?;
        let repo_url = repo.path().to_string_lossy().to_string();
        let db = Arc::new(Database::open_in_memory().await?);
        let service = default_branch_maintenance_service_with_database(db);

        let refresh = service
            .refresh(
                branch_key(&repo_url),
                BranchMaintenancePolicy::default(),
                RefreshTrigger::Manual,
            )
            .await;
        let result = refresh
            .status
            .last_result
            .as_ref()
            .context(log_context(&log_path, "refresh did not record a result"))?;

        ensure!(
            result.outcome == BranchMaintenanceOutcome::Failed,
            "{}",
            log_context(
                &log_path,
                &format!("expected Failed, got {:?}", result.outcome)
            )
        );
        ensure!(
            result.resolved_source_commit.as_deref() == Some(commit.as_str()),
            "{}",
            log_context(
                &log_path,
                &format!(
                    "expected resolved commit {}, got {:?}",
                    commit, result.resolved_source_commit
                )
            )
        );
        ensure!(
            result.message.contains("no Layer-4 artifact builder is configured"),
            "{}",
            log_context(
                &log_path,
                &format!(
                    "miss did not surface unsupported-builder failure: {}",
                    result.message
                )
            )
        );
        ensure!(
            result.artifact.is_none(),
            "{}",
            log_context(
                &log_path,
                &format!("miss unexpectedly reported artifact {:?}", result.artifact)
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn default_dependencies_branch_maintenance_service_uses_db_catalog() -> Result<()> {
        let log_path =
            test_log_path("default_dependencies_branch_maintenance_service_uses_db_catalog")?;
        append_log(
            &log_path,
            "starting dependency-wiring DB-backed catalog test\n",
        )?;

        let deps = DefaultServerDependencies::new_read_only(crate::config::ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        })
        .await?;
        let (state, abort_handles) = deps.into_state_with_abort_handles();
        ensure!(
            abort_handles.is_empty(),
            "{}",
            log_context(
                &log_path,
                "read-only dependencies unexpectedly started tasks"
            )
        );

        let (repo, commit) = create_git_repo(&log_path)?;
        let repo_url = repo.path().to_string_lossy().to_string();
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(state.db.pool(), &tenant);
        let record = store
            .record_layer4_branch_starting_point_artifact(&layer4_params(
                &repo_url,
                &commit,
                Some("refs/heads/main"),
                "oci://dependency-wiring",
            ))
            .await?;
        let service = state.branch_maintenance_service.as_ref().context(log_context(
            &log_path,
            "dependencies did not wire a service",
        ))?;

        let refresh = service
            .refresh(
                branch_key(&repo_url),
                BranchMaintenancePolicy::default(),
                RefreshTrigger::Manual,
            )
            .await;
        let result = refresh
            .status
            .last_result
            .as_ref()
            .context(log_context(&log_path, "refresh did not record a result"))?;

        ensure!(
            result.outcome == BranchMaintenanceOutcome::AlreadyCurrent,
            "{}",
            log_context(
                &log_path,
                &format!(
                    "dependency-wired service did not find DB artifact {:?}: {:?}",
                    record.artifact_identity, result
                )
            )
        );
        Ok(())
    }

    fn branch_key(repo_url: &str) -> BranchMaintenanceKey {
        BranchMaintenanceKey {
            project: "agent-harbor".to_string(),
            repo_url: repo_url.to_string(),
            ref_name: "refs/heads/main".to_string(),
            environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalHost,
                name: "host".to_string(),
            },
            architecture: StartingPointArchitecture::current(),
            artifact_kind: StartingPointArtifactKind::OciImage,
        }
    }

    fn layer4_params(
        repo_url: &str,
        commit: &str,
        source_ref: Option<&str>,
        provider_reference: &str,
    ) -> RecordLayer4BranchStartingPointArtifactParams {
        RecordLayer4BranchStartingPointArtifactParams {
            repo_url: repo_url.to_string(),
            resolved_source_commit: commit.to_string(),
            source_ref: source_ref.map(str::to_string),
            recipe_cache_key: format!("recipe-{provider_reference}"),
            recipe_name: "m64-db-catalog-test".to_string(),
            mode: "clean".to_string(),
            parent_artifact_identity: "sp-artifact-parent-db-catalog".to_string(),
            artifact_kind: StartingPointArtifactKind::OciImage,
            provider: "mock-image".to_string(),
            provider_reference: provider_reference.to_string(),
            execution_environment: StartingPointExecutionEnvironment {
                kind: StartingPointExecutionEnvironmentKind::LocalHost,
                name: "host".to_string(),
            },
            architecture: StartingPointArchitecture::current(),
            size_bytes: 4096,
            actual_size_bytes: Some(2048),
            logical_size_bytes: Some(4096),
            build_duration: Duration::from_millis(250),
            created_at: Utc::now(),
        }
    }

    fn create_git_repo(log_path: &Path) -> Result<(TempDir, String)> {
        let repo = tempfile::tempdir()?;
        run_git(repo.path(), &["init"], log_path)?;
        run_git(repo.path(), &["config", "user.name", "AH Test"], log_path)?;
        run_git(
            repo.path(),
            &["config", "user.email", "ah-test@example.invalid"],
            log_path,
        )?;
        std::fs::write(repo.path().join("README.md"), b"test repo\n")?;
        run_git(repo.path(), &["add", "README.md"], log_path)?;
        run_git(repo.path(), &["commit", "-m", "initial"], log_path)?;
        run_git(repo.path(), &["branch", "-M", "main"], log_path)?;
        let commit = run_git(repo.path(), &["rev-parse", "refs/heads/main"], log_path)?;
        Ok((repo, commit))
    }

    fn run_git(repo: &Path, args: &[&str], log_path: &Path) -> Result<String> {
        append_log(
            log_path,
            &format!("git -C {} {}\n", repo.display(), args.join(" ")),
        )?;
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "AH Test")
            .env("GIT_AUTHOR_EMAIL", "ah-test@example.invalid")
            .env("GIT_COMMITTER_NAME", "AH Test")
            .env("GIT_COMMITTER_EMAIL", "ah-test@example.invalid")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .with_context(|| log_context(log_path, "failed to spawn git"))?;
        append_log(log_path, &String::from_utf8_lossy(&output.stdout))?;
        append_log(log_path, &String::from_utf8_lossy(&output.stderr))?;
        ensure!(
            output.status.success(),
            "{}",
            log_context(
                log_path,
                &format!(
                    "git {} failed with status {}",
                    args.join(" "),
                    output.status
                )
            )
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    fn test_log_path(test_name: &str) -> Result<PathBuf> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-rest-server")
            .join("branch-maintenance-catalog");
        std::fs::create_dir_all(&log_dir)?;
        Ok(log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4())))
    }

    fn append_log(log_path: &Path, message: &str) -> Result<()> {
        use std::io::Write;

        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        file.write_all(message.as_bytes())?;
        Ok(())
    }

    fn log_context(log_path: &Path, message: &str) -> String {
        let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("{message}; log={} size={}B", log_path.display(), size)
    }
}
