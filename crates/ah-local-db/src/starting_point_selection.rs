// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared selection helpers for image-backed Layer-4 starting points.

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifactKind, StartingPointExecutionEnvironment,
    StartingPointExecutionEnvironmentKind,
};

use crate::models::StartingPointRecord;

/// Requested starting-point mode for image-backed launch selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartingPointImageSelectionMode {
    Auto,
    Clean,
    Dirty,
}

impl StartingPointImageSelectionMode {
    fn record_kind(self) -> &'static str {
        match self {
            Self::Auto | Self::Clean => "clean-build",
            Self::Dirty => "dirty",
        }
    }
}

/// Source selectors used when matching a starting-point record to a launch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StartingPointSourceSelector<'a> {
    pub repo_url: Option<&'a str>,
    pub commit: Option<&'a str>,
    pub branch: Option<&'a str>,
}

impl<'a> StartingPointSourceSelector<'a> {
    pub fn new(
        repo_url: Option<&'a str>,
        commit: Option<&'a str>,
        branch: Option<&'a str>,
    ) -> Self {
        Self {
            repo_url: repo_url.and_then(non_blank),
            commit: commit.and_then(non_blank),
            branch: branch.and_then(non_blank),
        }
    }
}

/// Runtime selectors that must match a provider-native image artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartingPointRuntimeSelector {
    pub artifact_kind: StartingPointArtifactKind,
    pub execution_environment_kind: StartingPointExecutionEnvironmentKind,
}

impl StartingPointRuntimeSelector {
    pub fn new(
        artifact_kind: StartingPointArtifactKind,
        execution_environment_kind: StartingPointExecutionEnvironmentKind,
    ) -> Self {
        Self {
            artifact_kind,
            execution_environment_kind,
        }
    }
}

/// Select the newest active image-backed Layer-4 starting-point record that
/// matches the requested mode, source, and runtime selectors.
///
/// Ordering follows the launch path semantics: `artifact_created_at` wins over
/// row `created_at`, and record ID is used as a deterministic tie-break.
pub fn select_image_backed_layer4_record<'a>(
    records: &'a [StartingPointRecord],
    mode: StartingPointImageSelectionMode,
    source: &StartingPointSourceSelector<'_>,
    runtime: &StartingPointRuntimeSelector,
) -> Option<&'a StartingPointRecord> {
    records
        .iter()
        .filter(|record| record.status == "active")
        .filter(|record| record.kind == mode.record_kind())
        .filter(|record| image_backed_layer4_record(record))
        .filter(|record| record_matches_source(record, source))
        .filter(|record| record_matches_runtime(record, runtime))
        .max_by(|left, right| {
            record_created_sort_key(left)
                .cmp(record_created_sort_key(right))
                .then_with(|| left.id.cmp(&right.id))
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExactStartingPointImageSelectionError {
    Missing {
        id: String,
    },
    NotActive {
        id: String,
        status: String,
    },
    NotImageBackedLayer4 {
        id: String,
    },
    RuntimeMismatch {
        id: String,
        expected_artifact_kind: StartingPointArtifactKind,
        expected_execution_environment_kind: StartingPointExecutionEnvironmentKind,
    },
    MissingProviderNativeArtifactRef {
        id: String,
    },
}

impl std::fmt::Display for ExactStartingPointImageSelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing { id } => write!(
                f,
                "starting point '{id}' was not found in the local starting-point store"
            ),
            Self::NotActive { id, status } => {
                write!(f, "starting point '{id}' is not active (status: {status})")
            }
            Self::NotImageBackedLayer4 { id } => write!(
                f,
                "starting point '{id}' is not an image-backed Layer-4 artifact"
            ),
            Self::RuntimeMismatch {
                id,
                expected_artifact_kind,
                expected_execution_environment_kind,
            } => write!(
                f,
                "starting point '{id}' is not compatible with the target runtime; expected artifact kind '{}' and execution environment '{}'",
                expected_artifact_kind.as_str(),
                execution_environment_kind_label(*expected_execution_environment_kind)
            ),
            Self::MissingProviderNativeArtifactRef { id } => write!(
                f,
                "starting point '{id}' is missing a provider-native image reference"
            ),
        }
    }
}

impl std::error::Error for ExactStartingPointImageSelectionError {}

/// Validate a specific active Layer-4 image-backed starting-point record and
/// return the provider-native image reference needed by launchers.
pub fn validate_exact_image_backed_layer4_record(
    record: Option<&StartingPointRecord>,
    id: &str,
    runtime: &StartingPointRuntimeSelector,
) -> Result<ProviderNativeArtifactRef, ExactStartingPointImageSelectionError> {
    let id_string = || id.to_string();
    let Some(record) = record else {
        return Err(ExactStartingPointImageSelectionError::Missing { id: id_string() });
    };
    if record.status != "active" {
        return Err(ExactStartingPointImageSelectionError::NotActive {
            id: id_string(),
            status: record.status.clone(),
        });
    }
    if !image_backed_layer4_record(record) {
        return Err(
            ExactStartingPointImageSelectionError::NotImageBackedLayer4 { id: id_string() },
        );
    }
    if !record_matches_runtime(record, runtime) {
        return Err(ExactStartingPointImageSelectionError::RuntimeMismatch {
            id: id_string(),
            expected_artifact_kind: runtime.artifact_kind,
            expected_execution_environment_kind: runtime.execution_environment_kind,
        });
    }
    provider_native_artifact_ref(record).ok_or_else(|| {
        ExactStartingPointImageSelectionError::MissingProviderNativeArtifactRef { id: id_string() }
    })
}

/// Return the provider-native image reference for a selected artifact record.
pub fn provider_native_artifact_ref(
    record: &StartingPointRecord,
) -> Option<ProviderNativeArtifactRef> {
    record
        .provider_artifact_ref_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<ProviderNativeArtifactRef>(json).ok())
        .or_else(|| {
            let storage = serde_json::from_str::<serde_json::Value>(&record.storage_json).ok()?;
            let provider = storage
                .get("provider")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            let reference = storage.get("reference").and_then(|value| value.as_str())?;
            Some(ProviderNativeArtifactRef {
                provider,
                reference: reference.to_string(),
                metadata: Default::default(),
            })
        })
}

/// True when a record is backed by a provider image artifact at Layer 4.
pub fn image_backed_layer4_record(record: &StartingPointRecord) -> bool {
    if matches!(
        record.artifact_kind.as_deref(),
        Some("filesystem-snapshot") | None
    ) {
        return false;
    }
    let Ok(storage) = serde_json::from_str::<serde_json::Value>(&record.storage_json) else {
        return false;
    };
    storage.get("type").and_then(|value| value.as_str()) == Some("image-artifact")
        && storage.get("layer").and_then(|value| value.as_u64()) == Some(4)
}

/// Match source the same way the REST launch selector does: commit takes
/// precedence; branch/ref compatibility is considered only when no commit is
/// available.
pub fn record_matches_source(
    record: &StartingPointRecord,
    source: &StartingPointSourceSelector<'_>,
) -> bool {
    if let Some(repo_url) = source.repo_url {
        if record.repo_url != repo_url {
            return false;
        }
    }
    if let Some(commit) = source.commit {
        return record.base_commit == commit
            || record.resolved_source_commit.as_deref() == Some(commit);
    }
    if let Some(branch) = source.branch {
        return record.source_ref.as_deref().is_none_or(|source_ref| {
            source_ref == branch
                || source_ref.strip_prefix("refs/heads/").is_some_and(|short| short == branch)
        });
    }
    true
}

/// Match provider-neutral image kind and execution environment family.
pub fn record_matches_runtime(
    record: &StartingPointRecord,
    runtime: &StartingPointRuntimeSelector,
) -> bool {
    if record.artifact_kind.as_deref() != Some(runtime.artifact_kind.as_str()) {
        return false;
    }
    let Some(record_environment) = record
        .execution_environment_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<StartingPointExecutionEnvironment>(json).ok())
    else {
        return false;
    };
    record_environment.kind == runtime.execution_environment_kind
}

pub fn record_created_sort_key(record: &StartingPointRecord) -> &str {
    record.artifact_created_at.as_deref().unwrap_or(record.created_at.as_str())
}

fn execution_environment_kind_label(kind: StartingPointExecutionEnvironmentKind) -> &'static str {
    match kind {
        StartingPointExecutionEnvironmentKind::LocalHost => "local-host",
        StartingPointExecutionEnvironmentKind::Devcontainer => "devcontainer",
        StartingPointExecutionEnvironmentKind::LocalVm => "local-vm",
        StartingPointExecutionEnvironmentKind::CloudVm => "cloud-vm",
        StartingPointExecutionEnvironmentKind::RemoteHost => "remote-host",
        StartingPointExecutionEnvironmentKind::Custom => "custom",
    }
}

fn non_blank(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::path::PathBuf;

    use super::*;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-local-db-test-logs");
            std::fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    struct Layer4RecordSpec<'a> {
        id: &'a str,
        repo_url: &'a str,
        kind: &'a str,
        commit: &'a str,
        source_ref: Option<&'a str>,
        artifact_kind: StartingPointArtifactKind,
        environment_kind: StartingPointExecutionEnvironmentKind,
        created_at: &'a str,
        provider_reference: &'a str,
    }

    fn layer4_record(spec: Layer4RecordSpec<'_>) -> StartingPointRecord {
        let provider_ref = ProviderNativeArtifactRef {
            provider: "test".to_string(),
            reference: spec.provider_reference.to_string(),
            metadata: BTreeMap::new(),
        };
        StartingPointRecord {
            id: spec.id.to_string(),
            kind: spec.kind.to_string(),
            repo_url: spec.repo_url.to_string(),
            base_commit: spec.commit.to_string(),
            working_copy_patch: None,
            storage_json: serde_json::json!({
                "type": "image-artifact",
                "layer": 4,
                "provider": provider_ref.provider.clone(),
                "reference": provider_ref.reference.clone(),
            })
            .to_string(),
            created_at: "2026-07-01T00:00:00Z".to_string(),
            disk_usage_bytes: 0,
            creation_duration_ms: 0,
            status: "active".to_string(),
            tombstoned_at: None,
            updated_at: "2026-07-01T00:00:00Z".to_string(),
            last_used_at: None,
            use_count: 0,
            artifact_json: None,
            artifact_kind: Some(spec.artifact_kind.as_str().to_string()),
            artifact_identity: Some(format!("artifact-{}", spec.id)),
            parent_artifact_identity: Some("artifact-parent".to_string()),
            recipe_cache_key: Some("recipe-cache-key".to_string()),
            resolved_source_commit: Some(spec.commit.to_string()),
            source_ref: spec.source_ref.map(str::to_string),
            execution_environment_json: Some(
                serde_json::to_string(&StartingPointExecutionEnvironment {
                    kind: spec.environment_kind,
                    name: "test-runtime".to_string(),
                })
                .expect("serialize environment"),
            ),
            architecture_json: None,
            provider_artifact_ref_json: Some(
                serde_json::to_string(&provider_ref).expect("serialize provider ref"),
            ),
            artifact_size_bytes: Some(0),
            artifact_build_duration_ms: Some(0),
            artifact_created_at: Some(spec.created_at.to_string()),
            artifact_last_used_at: None,
            artifact_use_count: Some(0),
            retention_class: Some("cache".to_string()),
        }
    }

    #[test]
    fn selector_prefers_newest_matching_clean_image_and_rejects_runtime_mismatch() {
        let mut log = TestLog::new(
            "selector-prefers-newest-matching-clean-image-and-rejects-runtime-mismatch",
        );
        let repo_url = "https://example.invalid/repo.git";
        let records = vec![
            layer4_record(Layer4RecordSpec {
                id: "old-devcontainer",
                repo_url,
                kind: "clean-build",
                commit: "commit-a",
                source_ref: Some("refs/heads/main"),
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                created_at: "2026-07-01T01:00:00Z",
                provider_reference: "registry.example/repo:old",
            }),
            layer4_record(Layer4RecordSpec {
                id: "new-local-host",
                repo_url,
                kind: "clean-build",
                commit: "commit-a",
                source_ref: Some("refs/heads/main"),
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::LocalHost,
                created_at: "2026-07-01T03:00:00Z",
                provider_reference: "registry.example/repo:wrong-runtime",
            }),
            layer4_record(Layer4RecordSpec {
                id: "new-devcontainer",
                repo_url,
                kind: "clean-build",
                commit: "commit-a",
                source_ref: Some("refs/heads/main"),
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                created_at: "2026-07-01T02:00:00Z",
                provider_reference: "registry.example/repo:new",
            }),
        ];
        let source = StartingPointSourceSelector::new(Some(repo_url), Some("commit-a"), None);
        let runtime = StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
        );

        let selected = select_image_backed_layer4_record(
            &records,
            StartingPointImageSelectionMode::Auto,
            &source,
            &runtime,
        )
        .expect("expected matching devcontainer image");

        log.record(format!("selected={}", selected.id));
        assert_eq!(selected.id, "new-devcontainer");
        assert_eq!(
            provider_native_artifact_ref(selected).expect("provider ref").reference,
            "registry.example/repo:new"
        );

        let vm_runtime = StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
        );
        assert!(
            select_image_backed_layer4_record(
                &records,
                StartingPointImageSelectionMode::Auto,
                &source,
                &vm_runtime,
            )
            .is_none(),
            "newer local-host OCI artifacts must not be selected for VM launch"
        );
    }

    #[test]
    fn selector_uses_branch_compatibility_only_when_commit_absent() {
        let mut log = TestLog::new("selector-uses-branch-compatibility-only-when-commit-absent");
        let repo_url = "https://example.invalid/repo.git";
        let records = vec![
            layer4_record(Layer4RecordSpec {
                id: "main-record",
                repo_url,
                kind: "clean-build",
                commit: "commit-a",
                source_ref: Some("refs/heads/main"),
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
                created_at: "2026-07-01T01:00:00Z",
                provider_reference: "local-vm:main",
            }),
            layer4_record(Layer4RecordSpec {
                id: "feature-record",
                repo_url,
                kind: "clean-build",
                commit: "commit-b",
                source_ref: Some("feature"),
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
                environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
                created_at: "2026-07-01T02:00:00Z",
                provider_reference: "local-vm:feature",
            }),
        ];
        let runtime = StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
        );

        let by_branch = select_image_backed_layer4_record(
            &records,
            StartingPointImageSelectionMode::Clean,
            &StartingPointSourceSelector::new(Some(repo_url), None, Some("main")),
            &runtime,
        )
        .expect("branch should match refs/heads/main");
        log.record(format!("by_branch={}", by_branch.id));
        assert_eq!(by_branch.id, "main-record");

        let by_commit = select_image_backed_layer4_record(
            &records,
            StartingPointImageSelectionMode::Clean,
            &StartingPointSourceSelector::new(Some(repo_url), Some("commit-b"), Some("main")),
            &runtime,
        )
        .expect("commit should take precedence over branch");
        log.record(format!("by_commit={}", by_commit.id));
        assert_eq!(by_commit.id, "feature-record");
    }

    #[test]
    fn selector_keeps_clean_auto_and_dirty_modes_separate() {
        let mut log = TestLog::new("selector-keeps-clean-auto-and-dirty-modes-separate");
        let repo_url = "https://example.invalid/repo.git";
        let records = vec![
            layer4_record(Layer4RecordSpec {
                id: "clean-record",
                repo_url,
                kind: "clean-build",
                commit: "commit-a",
                source_ref: Some("refs/heads/main"),
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                created_at: "2026-07-01T01:00:00Z",
                provider_reference: "registry.example/repo:clean",
            }),
            layer4_record(Layer4RecordSpec {
                id: "dirty-record",
                repo_url,
                kind: "dirty",
                commit: "commit-a",
                source_ref: Some("refs/heads/main"),
                artifact_kind: StartingPointArtifactKind::OciImage,
                environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
                created_at: "2026-07-01T02:00:00Z",
                provider_reference: "registry.example/repo:dirty",
            }),
        ];
        let source = StartingPointSourceSelector::new(Some(repo_url), Some("commit-a"), None);
        let runtime = StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
        );

        let auto = select_image_backed_layer4_record(
            &records,
            StartingPointImageSelectionMode::Auto,
            &source,
            &runtime,
        )
        .expect("auto should select a clean image");
        let clean = select_image_backed_layer4_record(
            &records,
            StartingPointImageSelectionMode::Clean,
            &source,
            &runtime,
        )
        .expect("clean should select a clean image");
        let dirty = select_image_backed_layer4_record(
            &records,
            StartingPointImageSelectionMode::Dirty,
            &source,
            &runtime,
        )
        .expect("dirty should select a dirty image");

        log.record(format!(
            "auto={} clean={} dirty={}",
            auto.id, clean.id, dirty.id
        ));
        assert_eq!(auto.id, "clean-record");
        assert_eq!(clean.id, "clean-record");
        assert_eq!(dirty.id, "dirty-record");
    }

    #[test]
    fn exact_selector_returns_provider_ref_for_compatible_image_backed_id() {
        let mut log =
            TestLog::new("exact-selector-returns-provider-ref-for-compatible-image-backed-id");
        let record = layer4_record(Layer4RecordSpec {
            id: "devcontainer-record",
            repo_url: "https://example.invalid/repo.git",
            kind: "clean-build",
            commit: "commit-a",
            source_ref: Some("refs/heads/main"),
            artifact_kind: StartingPointArtifactKind::OciImage,
            environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "registry.example/repo:exact",
        });
        let runtime = StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
        );

        let provider_ref =
            validate_exact_image_backed_layer4_record(Some(&record), &record.id, &runtime)
                .expect("compatible exact image-backed record should resolve");

        log.record(format!("provider_ref={}", provider_ref.reference));
        assert_eq!(provider_ref.reference, "registry.example/repo:exact");
    }

    #[test]
    fn exact_selector_rejects_missing_inactive_non_image_missing_ref_and_runtime_mismatch() {
        let mut log = TestLog::new(
            "exact-selector-rejects-missing-inactive-non-image-missing-ref-and-runtime-mismatch",
        );
        let runtime = StartingPointRuntimeSelector::new(
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
        );

        let missing = validate_exact_image_backed_layer4_record(None, "missing-record", &runtime)
            .expect_err("missing exact ID should fail closed");
        assert_eq!(
            missing,
            ExactStartingPointImageSelectionError::Missing {
                id: "missing-record".to_string()
            }
        );

        let mut inactive = layer4_record(Layer4RecordSpec {
            id: "inactive-record",
            repo_url: "https://example.invalid/repo.git",
            kind: "clean-build",
            commit: "commit-a",
            source_ref: Some("refs/heads/main"),
            artifact_kind: StartingPointArtifactKind::OciImage,
            environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "registry.example/repo:inactive",
        });
        inactive.status = "tombstoned".to_string();
        let inactive_error =
            validate_exact_image_backed_layer4_record(Some(&inactive), &inactive.id, &runtime)
                .expect_err("inactive exact ID should fail closed");
        assert_eq!(
            inactive_error,
            ExactStartingPointImageSelectionError::NotActive {
                id: "inactive-record".to_string(),
                status: "tombstoned".to_string(),
            }
        );

        let mut non_image = layer4_record(Layer4RecordSpec {
            id: "filesystem-record",
            repo_url: "https://example.invalid/repo.git",
            kind: "clean-build",
            commit: "commit-a",
            source_ref: Some("refs/heads/main"),
            artifact_kind: StartingPointArtifactKind::FilesystemSnapshot,
            environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "registry.example/repo:filesystem",
        });
        non_image.storage_json = serde_json::json!({
            "type": "filesystem-snapshot",
            "layer": 4,
        })
        .to_string();
        let non_image_error =
            validate_exact_image_backed_layer4_record(Some(&non_image), &non_image.id, &runtime)
                .expect_err("non-image exact ID should fail closed");
        assert_eq!(
            non_image_error,
            ExactStartingPointImageSelectionError::NotImageBackedLayer4 {
                id: "filesystem-record".to_string()
            }
        );

        let incompatible = layer4_record(Layer4RecordSpec {
            id: "local-vm-record",
            repo_url: "https://example.invalid/repo.git",
            kind: "clean-build",
            commit: "commit-a",
            source_ref: Some("refs/heads/main"),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            environment_kind: StartingPointExecutionEnvironmentKind::LocalVm,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "local-vm:exact",
        });
        let incompatible_error = validate_exact_image_backed_layer4_record(
            Some(&incompatible),
            &incompatible.id,
            &runtime,
        )
        .expect_err("runtime-incompatible exact ID should fail closed");
        assert_eq!(
            incompatible_error,
            ExactStartingPointImageSelectionError::RuntimeMismatch {
                id: "local-vm-record".to_string(),
                expected_artifact_kind: StartingPointArtifactKind::OciImage,
                expected_execution_environment_kind:
                    StartingPointExecutionEnvironmentKind::Devcontainer,
            }
        );

        let mut missing_ref = layer4_record(Layer4RecordSpec {
            id: "missing-ref-record",
            repo_url: "https://example.invalid/repo.git",
            kind: "clean-build",
            commit: "commit-a",
            source_ref: Some("refs/heads/main"),
            artifact_kind: StartingPointArtifactKind::OciImage,
            environment_kind: StartingPointExecutionEnvironmentKind::Devcontainer,
            created_at: "2026-07-01T01:00:00Z",
            provider_reference: "registry.example/repo:missing-ref",
        });
        missing_ref.provider_artifact_ref_json = None;
        missing_ref.storage_json = serde_json::json!({
            "type": "image-artifact",
            "layer": 4,
            "provider": "test",
        })
        .to_string();
        let missing_ref_error = validate_exact_image_backed_layer4_record(
            Some(&missing_ref),
            &missing_ref.id,
            &runtime,
        )
        .expect_err("exact image without provider ref should fail closed");
        assert_eq!(
            missing_ref_error,
            ExactStartingPointImageSelectionError::MissingProviderNativeArtifactRef {
                id: "missing-ref-record".to_string()
            }
        );

        log.record("exact validation rejected all invalid records");
    }
}
