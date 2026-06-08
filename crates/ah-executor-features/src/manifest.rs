// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-side YAML manifest reader and merge logic.
//!
//! The manifest at `/etc/agent-harbor/executor-features.yaml`
//! (Linux/macOS) or `%ProgramData%\AgentHarbor\executor-features.yaml`
//! (Windows) lets the operator layer extra features, attribute patches,
//! or health overrides on top of the probe library's discovery output.
//!
//! See `specs/Public/Executor-Enrollment.md` § 6.8 "Executor-side
//! manifest".

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Environment variable that, when set, overrides the platform-default
/// manifest path. Useful for tests and per-user installs.
pub const MANIFEST_ENV_VAR: &str = "AH_EXECUTOR_FEATURES_MANIFEST";

/// Reasons [`FeatureManifest::parse_str`] can fail.
#[derive(Debug)]
pub enum ManifestParseError {
    /// The YAML itself was malformed (bad indentation, unmatched
    /// quote, etc.).
    Yaml(serde_yaml::Error),
    /// The YAML parsed but the value did not match the
    /// [`FeatureManifest`] schema.
    Schema(serde_json::Error),
}

impl std::fmt::Display for ManifestParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestParseError::Yaml(e) => write!(f, "yaml syntax: {e}"),
            ManifestParseError::Schema(e) => write!(f, "schema: {e}"),
        }
    }
}

impl std::error::Error for ManifestParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ManifestParseError::Yaml(e) => Some(e),
            ManifestParseError::Schema(e) => Some(e),
        }
    }
}

/// Parsed YAML manifest layered on top of probe results.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FeatureManifest {
    /// Features the manifest explicitly advertises. Merged on top of
    /// probe results: if a probe already produced a feature with the
    /// same name, the manifest entry REPLACES it. If no probe produced
    /// it, the manifest entry is APPENDED.
    #[serde(default)]
    pub features: Vec<FeatureDescriptor>,

    /// Patch instructions applied to probe-discovered (or manifest-
    /// added) features. Each override matches by name; the override
    /// patches attributes / scope / health in place. Unmatched
    /// overrides are recorded as warnings (not errors).
    #[serde(default)]
    pub overrides: Vec<FeatureOverride>,
}

/// A single patch instruction in the manifest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureOverride {
    /// Canonical feature name the patch targets.
    pub name: FeatureName,
    /// Optional attribute patch: overlay these keys on top of the
    /// feature's existing attribute bag. Keys not listed here are
    /// preserved.
    #[serde(default)]
    pub attributes: Option<BTreeMap<String, serde_json::Value>>,
    /// Optional scope replacement.
    #[serde(default)]
    pub scope: Option<FeatureScope>,
    /// Optional health replacement.
    #[serde(default)]
    pub health: Option<FeatureHealth>,
}

impl FeatureManifest {
    /// Loads the manifest from the platform-default path, with the
    /// env-var override `AH_EXECUTOR_FEATURES_MANIFEST` taking
    /// precedence. If the file does not exist, returns
    /// `Ok(Default::default())` (the manifest is optional).
    pub async fn load_default() -> anyhow::Result<Self> {
        let path = match std::env::var_os(MANIFEST_ENV_VAR) {
            Some(s) => PathBuf::from(s),
            None => Self::default_path(),
        };
        Self::load_from(&path).await
    }

    /// Loads the manifest from an explicit path. Returns
    /// `Ok(Default::default())` if the file does not exist; returns an
    /// error if the file exists but cannot be parsed.
    ///
    /// Parsing routes the YAML through `serde_json::Value` as an
    /// intermediate so that externally-tagged enums (e.g.
    /// [`FeatureHealth::Unavailable`]) use the JSON-style map shape
    /// shown in the spec (`unavailable: { reason: "..." }`) rather than
    /// serde_yaml 0.9's tag form (`!unavailable\nreason: "..."`). This
    /// keeps the manifest YAML human-friendly and matches the example
    /// in `specs/Public/Executor-Enrollment.md` § 6.8.
    pub async fn load_from(path: &Path) -> anyhow::Result<Self> {
        let contents = match tokio::fs::read_to_string(path).await {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(e) => {
                return Err(anyhow::Error::new(e).context(format!(
                    "failed to read executor features manifest at {}",
                    path.display()
                )));
            }
        };
        Self::parse_str(&contents).map_err(|e| {
            anyhow::anyhow!(
                "failed to parse YAML in executor features manifest at {}: {}",
                path.display(),
                e
            )
        })
    }

    /// Parses the manifest from a YAML string. Exposed for testing
    /// and for callers that already have the bytes in memory (e.g. a
    /// config-as-code scenario).
    pub fn parse_str(contents: &str) -> Result<Self, ManifestParseError> {
        // Route the YAML through serde_json::Value: serde_yaml decodes
        // into a serde_json::Value, then serde_json decodes the Value
        // into the typed manifest. This works because serde_json's
        // decoder understands the JSON-style externally-tagged enum
        // shape that the spec uses, whereas serde_yaml 0.9 expects the
        // `!tag` form for enum variants with data.
        let value: serde_json::Value =
            serde_yaml::from_str(contents).map_err(ManifestParseError::Yaml)?;
        let manifest: Self = serde_json::from_value(value).map_err(ManifestParseError::Schema)?;
        Ok(manifest)
    }

    /// Returns the platform-default manifest path. This is the path
    /// used when the env-var override is unset.
    pub fn default_path() -> PathBuf {
        #[cfg(target_family = "unix")]
        {
            PathBuf::from("/etc/agent-harbor/executor-features.yaml")
        }
        #[cfg(target_family = "windows")]
        {
            PathBuf::from("C:\\ProgramData\\AgentHarbor\\executor-features.yaml")
        }
        #[cfg(not(any(target_family = "unix", target_family = "windows")))]
        {
            PathBuf::from("executor-features.yaml")
        }
    }
}

/// Result of merging probe output with the manifest.
#[derive(Debug, Clone, Default)]
pub struct MergedFeatures {
    /// Final merged feature list, sorted by canonical name.
    pub features: Vec<FeatureDescriptor>,
    /// Names of manifest overrides that did not match any feature in
    /// the merged set. Recorded for executor startup diagnostics.
    pub unmatched_overrides: Vec<FeatureName>,
}

/// Merges probe-discovered features with manifest features and
/// overrides.
///
/// Order per the spec:
///
/// 1. Probe results form the base.
/// 2. Manifest `features` are layered on top: a manifest feature with
///    the same canonical name as a probe feature REPLACES it; an
///    unknown manifest feature is APPENDED.
/// 3. Manifest `overrides` patch attributes / scope / health on
///    matching entries from the merged set. Unmatched overrides are
///    recorded in [`MergedFeatures::unmatched_overrides`].
pub fn merge_with_manifest(
    probed: Vec<FeatureDescriptor>,
    manifest: &FeatureManifest,
) -> MergedFeatures {
    // 1. Probes first; we maintain a Vec for stable ordering and a
    //    parallel index map by name.
    let mut features: Vec<FeatureDescriptor> = probed;
    let mut index: BTreeMap<String, usize> = features
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str().to_string(), i))
        .collect();

    // 2. Manifest `features`: REPLACE by name, otherwise APPEND.
    for incoming in &manifest.features {
        let key = incoming.name.as_str().to_string();
        if let Some(idx) = index.get(&key).copied() {
            features[idx] = incoming.clone();
        } else {
            let idx = features.len();
            features.push(incoming.clone());
            index.insert(key, idx);
        }
    }

    // 3. Apply overrides in declaration order. Track unmatched.
    let mut unmatched_overrides: Vec<FeatureName> = Vec::new();
    for ovr in &manifest.overrides {
        let key = ovr.name.as_str();
        match index.get(key).copied() {
            Some(idx) => {
                let f = &mut features[idx];
                if let Some(attr_patch) = &ovr.attributes {
                    for (k, v) in attr_patch {
                        f.attributes.insert(k.clone(), v.clone());
                    }
                }
                if let Some(scope) = &ovr.scope {
                    f.scope = scope.clone();
                }
                if let Some(health) = &ovr.health {
                    f.health = health.clone();
                }
            }
            None => {
                unmatched_overrides.push(ovr.name.clone());
            }
        }
    }

    // Sort by canonical name for determinism — keeps the merged
    // ordering consistent with the probe runner's output.
    features.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));

    MergedFeatures {
        features,
        unmatched_overrides,
    }
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    fn make_feature(name: &str, version: &str) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(name).unwrap(),
            version: version.to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    fn make_feature_with_attrs(
        name: &str,
        attrs: &[(&str, serde_json::Value)],
    ) -> FeatureDescriptor {
        let mut bag = BTreeMap::new();
        for (k, v) in attrs {
            bag.insert((*k).to_string(), v.clone());
        }
        FeatureDescriptor {
            name: FeatureName::new(name).unwrap(),
            version: "1.0.0".to_string(),
            attributes: bag,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    #[tokio::test]
    async fn manifest_load_from_explicit_path() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("executor-features.yaml");
        let yaml = r#"
features:
  - name: example.internal_doc_signer
    version: "1.0"
    attributes:
      ca: "internal-pki-root"
    scope: system_wide
    health: available
overrides:
  - name: vm.kvm
    health:
      unavailable:
        reason: "host policy disables nested virt"
"#;
        tokio::fs::write(&path, yaml).await.unwrap();

        let manifest = FeatureManifest::load_from(&path).await.unwrap();
        assert_eq!(manifest.features.len(), 1);
        assert_eq!(
            manifest.features[0].name.as_str(),
            "example.internal_doc_signer"
        );
        assert_eq!(
            manifest.features[0].attributes.get("ca"),
            Some(&json!("internal-pki-root"))
        );
        assert_eq!(manifest.overrides.len(), 1);
        assert_eq!(manifest.overrides[0].name.as_str(), "vm.kvm");
        match &manifest.overrides[0].health {
            Some(FeatureHealth::Unavailable { reason }) => {
                assert!(reason.contains("host policy"));
            }
            other => panic!("expected Unavailable health override, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn manifest_load_missing_returns_default() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("does-not-exist.yaml");
        let manifest = FeatureManifest::load_from(&path).await.unwrap();
        assert_eq!(manifest, FeatureManifest::default());
        assert!(manifest.features.is_empty());
        assert!(manifest.overrides.is_empty());
    }

    #[tokio::test]
    async fn manifest_load_invalid_yaml_errors() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("broken.yaml");
        // Garbage that is not parseable as our schema.
        tokio::fs::write(&path, "features: { this is: not valid").await.unwrap();

        let err = FeatureManifest::load_from(&path).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("failed to parse YAML"),
            "error message should mention YAML parse failure: {msg}"
        );
    }

    // Tests touching the process environment use an async-aware
    // mutex to avoid races between parallel test threads. Holding a
    // sync `std::sync::Mutex` guard across an `await` is forbidden by
    // clippy::await_holding_lock; the tokio mutex is the right tool.
    use tokio::sync::Mutex as TokioMutex;
    static ENV_MUTEX: TokioMutex<()> = TokioMutex::const_new(());

    #[tokio::test]
    async fn manifest_load_env_var_override() {
        // Hold the env mutex for the duration of this test; we mutate
        // a process-global state.
        let _guard = ENV_MUTEX.lock().await;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("env-override.yaml");
        let yaml = r#"
features:
  - name: example.env_override_marker
    version: "1.0"
    attributes: {}
    scope: system_wide
    health: available
"#;
        tokio::fs::write(&path, yaml).await.unwrap();

        // SAFETY: gated by ENV_MUTEX; tests don't fork after.
        unsafe { std::env::set_var(MANIFEST_ENV_VAR, &path) };
        let manifest = FeatureManifest::load_default().await.unwrap();
        // SAFETY: gated by ENV_MUTEX.
        unsafe { std::env::remove_var(MANIFEST_ENV_VAR) };

        assert_eq!(manifest.features.len(), 1);
        assert_eq!(
            manifest.features[0].name.as_str(),
            "example.env_override_marker"
        );
    }

    #[test]
    fn merge_overrides_apply() {
        // Probe detects browser.automation Available with one attribute.
        let probe = make_feature_with_attrs(
            "browser.automation",
            &[("engines", json!(["chromium"])), ("headed", json!(false))],
        );
        let manifest = FeatureManifest {
            features: vec![],
            overrides: vec![FeatureOverride {
                name: FeatureName::new("browser.automation").unwrap(),
                attributes: None,
                scope: None,
                health: Some(FeatureHealth::Unavailable {
                    reason: "disabled by policy".to_string(),
                }),
            }],
        };

        let merged = merge_with_manifest(vec![probe], &manifest);
        assert_eq!(merged.features.len(), 1);
        assert_eq!(merged.unmatched_overrides.len(), 0);
        match &merged.features[0].health {
            FeatureHealth::Unavailable { reason } => assert_eq!(reason, "disabled by policy"),
            other => panic!("expected Unavailable, got {other:?}"),
        }
        // Probe-only attributes retained.
        assert_eq!(
            merged.features[0].attributes.get("engines"),
            Some(&json!(["chromium"]))
        );
        assert_eq!(
            merged.features[0].attributes.get("headed"),
            Some(&json!(false))
        );
    }

    #[test]
    fn merge_overrides_attributes_patch() {
        let probe = make_feature_with_attrs(
            "browser.automation",
            &[("engines", json!(["chromium"])), ("headed", json!(false))],
        );
        let mut attr_patch = BTreeMap::new();
        attr_patch.insert("engines".to_string(), json!(["chromium", "firefox"]));
        let manifest = FeatureManifest {
            features: vec![],
            overrides: vec![FeatureOverride {
                name: FeatureName::new("browser.automation").unwrap(),
                attributes: Some(attr_patch),
                scope: None,
                health: None,
            }],
        };

        let merged = merge_with_manifest(vec![probe], &manifest);
        assert_eq!(merged.features.len(), 1);
        assert_eq!(merged.unmatched_overrides.len(), 0);
        assert_eq!(
            merged.features[0].attributes.get("engines"),
            Some(&json!(["chromium", "firefox"])),
            "override attribute should overwrite probe value"
        );
        assert_eq!(
            merged.features[0].attributes.get("headed"),
            Some(&json!(false)),
            "probe-only attribute should be preserved"
        );
    }

    #[test]
    fn merge_features_append_non_canonical() {
        let probe_a = make_feature("browser.automation", "1.0.0");
        let probe_b = make_feature("vm.kvm", "1.0.0");
        let manifest = FeatureManifest {
            features: vec![make_feature("example.internal_doc_signer", "1.0.0")],
            overrides: vec![],
        };

        let merged = merge_with_manifest(vec![probe_a, probe_b], &manifest);
        let names: Vec<&str> = merged.features.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"browser.automation"));
        assert!(names.contains(&"vm.kvm"));
        assert!(names.contains(&"example.internal_doc_signer"));
        assert_eq!(merged.features.len(), 3);
        assert!(merged.unmatched_overrides.is_empty());
    }

    #[test]
    fn merge_features_replace_canonical() {
        let probed = make_feature("browser.automation", "1.0.0");
        let manifest_feature = make_feature("browser.automation", "2.0.0");
        let manifest = FeatureManifest {
            features: vec![manifest_feature.clone()],
            overrides: vec![],
        };

        let merged = merge_with_manifest(vec![probed], &manifest);
        assert_eq!(merged.features.len(), 1);
        assert_eq!(merged.features[0].version, "2.0.0");
        assert!(merged.unmatched_overrides.is_empty());
    }

    #[test]
    fn merge_unmatched_overrides_recorded() {
        let probe = make_feature("browser.automation", "1.0.0");
        let manifest = FeatureManifest {
            features: vec![],
            overrides: vec![FeatureOverride {
                name: FeatureName::new("gpu.cuda").unwrap(),
                attributes: None,
                scope: None,
                health: Some(FeatureHealth::Unavailable {
                    reason: "no card".to_string(),
                }),
            }],
        };

        let merged = merge_with_manifest(vec![probe], &manifest);
        assert_eq!(merged.features.len(), 1);
        assert_eq!(merged.features[0].name.as_str(), "browser.automation");
        assert_eq!(merged.unmatched_overrides.len(), 1);
        assert_eq!(merged.unmatched_overrides[0].as_str(), "gpu.cuda");
    }
}
