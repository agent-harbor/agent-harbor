// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration for the session starting points subsystem.
//!
//! Starting points are pre-built, snapshot-backed workspace states from which
//! agent sessions can be launched almost instantly. This module defines the
//! configuration schema that controls how starting points are selected, created,
//! and cached.
//!
//! ## TOML Configuration
//!
//! ```toml
//! [starting-point]
//! mode = "auto"                    # auto, clean, dirty
//! build-command = "make -j$(nproc)" # Shell command for clean-build
//! max-age = "30d"                  # Maximum age before stale warning
//! include-untracked = false        # Include untracked files in dirty captures
//! exclude = [".git", "node_modules"] # Paths to exclude from capture
//!
//! [starting-point.cost-weights]
//! time = 1.0
//! space = 1.0
//! predictability = 1.0
//!
//! [starting-point.cache]
//! max-size = "10GiB"              # Maximum total cache size
//! eviction-threshold = "8GiB"     # Start eviction when exceeding this
//! per-repo-quota = "5GiB"         # Per-repository quota
//! tombstone-retention = "7d"      # How long to keep tombstone records
//!
//! [[starting-point.tracked-refs]]
//! project = "agent-harbor"
//! repo-url = "https://github.com/example/agent-harbor.git"
//! ref = "refs/heads/main"
//! refresh-cadence = "15m"
//! stale-after = "2h"
//!
//! [[starting-point.tracked-refs.execution-environments]]
//! kind = "local-vm"
//! name = "qemu-linux"
//! os = "linux"
//! arch = "x86_64"
//! artifact-kind = "local-vm-image"
//!
//! [starting-point.local-vm-image-launcher]
//! enabled = true
//! qemu-base-dir = "/var/lib/agent-harbor/qemu"
//! ```
//!
//! ## Environment Variables
//!
//! All fields can be overridden via `AH_STARTING_POINT_*` environment variables:
//!
//! ```text
//! AH_STARTING_POINT_MODE              -> starting-point.mode
//! AH_STARTING_POINT_BUILD_COMMAND     -> starting-point.build-command
//! AH_STARTING_POINT_COST_WEIGHTS_TIME -> starting-point.cost-weights.time
//! AH_STARTING_POINT_COST_WEIGHTS_SPACE -> starting-point.cost-weights.space
//! AH_STARTING_POINT_COST_WEIGHTS_PREDICTABILITY -> starting-point.cost-weights.predictability
//! AH_STARTING_POINT_CACHE_MAX_SIZE    -> starting-point.cache.max-size
//! AH_STARTING_POINT_LOCAL_VM_IMAGE_LAUNCHER_ENABLED -> starting-point.local-vm-image-launcher.enabled
//! AH_STARTING_POINT_LOCAL_VM_IMAGE_LAUNCHER_QEMU_BASE_DIR -> starting-point.local-vm-image-launcher.qemu-base-dir
//! ```
//!
//! The *interpreter* that runs `build-command` is selected by a separate,
//! general key family rather than by anything in this section — see
//! [`crate::command_execution`]:
//!
//! ```text
//! command-execution-shell        every OS   (env: AH_COMMAND_EXECUTION_SHELL)
//! command-execution-shell-<os>   one OS     (env: AH_COMMAND_EXECUTION_SHELL_<OS>)
//! ```
//!
//! ## Precedence (highest to lowest)
//!
//! 1. CLI flags (`--cost-weights`)
//! 2. Environment variables (`AH_STARTING_POINT_*`)
//! 3. Repo-user config (`.agents/config.user.toml`)
//! 4. Repo config (`.agents/config.toml`)
//! 5. User config (`~/.config/agent-harbor/config.toml`)
//! 6. System defaults

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Configuration for the starting-point subsystem.
///
/// Fields are `Option<T>` to support layered config merging -- only explicitly
/// set values participate in the merge. Unset fields fall back to defaults
/// via the `effective_*()` accessor methods.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct StartingPointConfig {
    /// Starting point selection mode: "auto", "clean", or "dirty".
    ///
    /// - `auto`: The system picks the optimal starting point based on cost weights.
    /// - `clean`: Always prefer clean-clone or clean-build starting points.
    /// - `dirty`: Always prefer dirty (workspace snapshot) starting points.
    ///
    /// Default: "auto"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,

    /// Shell command to run for the build step when creating clean-build starting points.
    ///
    /// Examples: `"make -j$(nproc)"`, `"cargo build"`, `"npm ci && npm run build"`
    ///
    /// By default the command is interpreted by the **platform's native command
    /// interpreter** — `sh -c` on Unix, `%ComSpec% /C` (i.e. `cmd.exe /C`) on
    /// Windows — chosen from the compile target alone, never by probing `PATH`
    /// for a POSIX shell. A command written in POSIX shell therefore will not
    /// run under `cmd.exe`; set [`crate::command_execution`]'s
    /// `command-execution-shell` (or `command-execution-shell-windows`, to
    /// change it on Windows only) to name a different interpreter. See
    /// `ah-starting-point`'s `build_shell` module and `docs/starting-points.md`.
    ///
    /// When not set, the `ah repo init` command can auto-detect a build command
    /// from common build system files (Makefile, Cargo.toml, package.json, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_command: Option<String>,

    /// Maximum age for starting points before they are considered stale.
    ///
    /// Format: duration string (e.g. "30d", "7d", "24h").
    ///
    /// Default: "30d"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age: Option<String>,

    /// Whether to include untracked files when capturing dirty starting points.
    ///
    /// Default: false
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_untracked: Option<bool>,

    /// Paths to exclude from starting point capture (glob patterns).
    ///
    /// Default: [".git", "node_modules", "target", "__pycache__"]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,

    /// Cost function weights for automatic starting point selection.
    ///
    /// These weights control the relative importance of time, space, and
    /// predictability when the mode is "auto". Only the ratios between
    /// weights matter, not their absolute values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_weights: Option<CostWeightsConfig>,

    /// Cache management configuration for the starting points subsystem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheConfig>,

    /// Branches or refs whose Layer-4 starting-point artifacts should be
    /// refreshed by the daemon/server maintenance loop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracked_refs: Option<Vec<TrackedRefConfig>>,

    /// Provider-native local VM image launcher configuration.
    ///
    /// The launcher is disabled by default so REST server startup does not
    /// probe QEMU/KVM or create the default `~/.ah-vm/qemu` state directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_vm_image_launcher: Option<LocalVmImageLauncherConfig>,
}

/// Configuration for launching Layer-4 local VM image artifacts through a
/// provider-native local QEMU/KVM runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct LocalVmImageLauncherConfig {
    /// Enable the QEMU/KVM-backed local VM image launcher.
    ///
    /// Defaults to `false`; when unset or false, REST server dependency
    /// construction remains side-effect-free and the local-VM route fails closed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,

    /// Base directory for QEMU/KVM VM state.
    ///
    /// When omitted and `enabled = true`, the launcher uses the ah-vm default
    /// `~/.ah-vm/qemu`. Operators can set this to an isolated service-owned
    /// directory to avoid sharing developer workstation VM state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qemu_base_dir: Option<PathBuf>,
}

/// A project ref that should be kept warm by branch maintenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct TrackedRefConfig {
    /// Stable project identifier used in status and lock keys.
    pub project: String,

    /// Repository URL or local repository identifier.
    pub repo_url: String,

    /// Git ref to fetch and resolve, for example `refs/heads/main`.
    #[serde(rename = "ref")]
    pub ref_name: String,

    /// Execution environments that should receive warmed Layer-4 artifacts.
    #[serde(default)]
    pub execution_environments: Vec<TrackedExecutionEnvironmentConfig>,

    /// Refresh cadence as a duration string, such as `15m` or `1h`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_cadence: Option<String>,

    /// Age after which an artifact is considered stale even if it targets the
    /// current commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<String>,

    /// Retention policy for older artifacts produced for this tracked ref.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention: Option<TrackedRefRetentionConfig>,
}

/// Execution environment selector for tracked-ref maintenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct TrackedExecutionEnvironmentConfig {
    /// Environment family, matching starting-point artifact environment kinds.
    pub kind: String,

    /// Stable environment name within the family.
    pub name: String,

    /// Operating-system selector for the target artifact.
    pub os: String,

    /// CPU architecture selector for the target artifact.
    pub arch: String,

    /// Optional architecture variant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,

    /// Artifact kind expected from the builder.
    pub artifact_kind: String,
}

/// Retention policy for maintained branch artifacts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct TrackedRefRetentionConfig {
    /// Minimum number of successful artifacts to retain for this ref and
    /// environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_successful: Option<u32>,

    /// Maximum age for retained artifacts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age: Option<String>,

    /// Retention class to write onto produced artifacts when supported by the
    /// backing store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_class: Option<String>,
}

/// Configurable weights for the cost function used in automatic selection.
///
/// Each weight controls how much the corresponding dimension contributes
/// to the overall cost. Only the ratios between weights matter -- e.g.
/// `time=2.0, space=1.0` means the system values launch speed twice as
/// much as storage footprint.
///
/// All weights default to 1.0 (equal importance) when not explicitly set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct CostWeightsConfig {
    /// Weight for the time dimension (higher = prefer fast-to-launch starting points).
    ///
    /// Default: 1.0
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<f64>,

    /// Weight for the space dimension (higher = prefer smaller starting points).
    ///
    /// Default: 1.0
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<f64>,

    /// Weight for the predictability dimension (higher = prefer clean starting points).
    ///
    /// Default: 1.0
    #[serde(skip_serializing_if = "Option::is_none")]
    pub predictability: Option<f64>,
}

/// Cache management configuration for starting points.
///
/// Controls the total cache footprint, per-repository quotas, and eviction
/// thresholds. All size fields accept byte strings with IEC binary suffixes
/// (e.g. "10GiB", "500MiB").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct CacheConfig {
    /// Maximum total cache size.
    ///
    /// Format: byte string (e.g. "10GiB", "500MiB").
    ///
    /// Default: "10GiB"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_size: Option<String>,

    /// Start eviction when cache exceeds this threshold.
    ///
    /// Should be less than `max-size` to provide a hysteresis buffer.
    ///
    /// Format: byte string (e.g. "8GiB").
    ///
    /// Default: "8GiB"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eviction_threshold: Option<String>,

    /// Per-repository storage quota.
    ///
    /// Format: byte string (e.g. "5GiB").
    ///
    /// Default: "5GiB"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_repo_quota: Option<String>,

    /// How long to keep tombstone records before purging.
    ///
    /// Tombstones track deleted starting points for diagnostic and audit
    /// purposes. After this retention period they are permanently removed.
    ///
    /// Format: duration string (e.g. "7d").
    ///
    /// Default: "7d"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tombstone_retention: Option<String>,
}

/// Default cost weight value used when no explicit weight is configured.
const DEFAULT_COST_WEIGHT: f64 = 1.0;

impl StartingPointConfig {
    /// Resolve the effective time cost weight, falling back to the default (1.0).
    pub fn effective_cost_weight_time(&self) -> f64 {
        self.cost_weights.as_ref().and_then(|cw| cw.time).unwrap_or(DEFAULT_COST_WEIGHT)
    }

    /// Resolve the effective space cost weight, falling back to the default (1.0).
    pub fn effective_cost_weight_space(&self) -> f64 {
        self.cost_weights
            .as_ref()
            .and_then(|cw| cw.space)
            .unwrap_or(DEFAULT_COST_WEIGHT)
    }

    /// Resolve the effective predictability cost weight, falling back to the default (1.0).
    pub fn effective_cost_weight_predictability(&self) -> f64 {
        self.cost_weights
            .as_ref()
            .and_then(|cw| cw.predictability)
            .unwrap_or(DEFAULT_COST_WEIGHT)
    }

    /// Resolve the effective mode, defaulting to "auto".
    pub fn effective_mode(&self) -> &str {
        self.mode.as_deref().unwrap_or("auto")
    }

    /// Resolve the effective build command, if configured.
    pub fn effective_build_command(&self) -> Option<&str> {
        self.build_command.as_deref()
    }

    /// Return whether provider-native local VM image launching is enabled.
    pub fn local_vm_image_launcher_enabled(&self) -> bool {
        self.local_vm_image_launcher
            .as_ref()
            .and_then(|config| config.enabled)
            .unwrap_or(false)
    }

    /// Resolve the optional QEMU/KVM state directory for local VM image
    /// launching.
    pub fn local_vm_image_launcher_qemu_base_dir(&self) -> Option<&Path> {
        self.local_vm_image_launcher
            .as_ref()
            .and_then(|config| config.qemu_base_dir.as_deref())
    }

    /// Merge another config into this one, with the other config taking precedence.
    ///
    /// Only non-None values from `other` are applied. This is used for config
    /// layer merging where higher-precedence layers override lower ones.
    pub fn merge(&mut self, other: &StartingPointConfig) {
        if other.mode.is_some() {
            self.mode.clone_from(&other.mode);
        }
        if other.build_command.is_some() {
            self.build_command.clone_from(&other.build_command);
        }
        if other.max_age.is_some() {
            self.max_age.clone_from(&other.max_age);
        }
        if other.include_untracked.is_some() {
            self.include_untracked = other.include_untracked;
        }
        if other.exclude.is_some() {
            self.exclude.clone_from(&other.exclude);
        }
        if let Some(ref other_cw) = other.cost_weights {
            let mut cw = self.cost_weights.clone().unwrap_or_default();
            if other_cw.time.is_some() {
                cw.time = other_cw.time;
            }
            if other_cw.space.is_some() {
                cw.space = other_cw.space;
            }
            if other_cw.predictability.is_some() {
                cw.predictability = other_cw.predictability;
            }
            self.cost_weights = Some(cw);
        }
        if let Some(ref other_cache) = other.cache {
            let mut cache = self.cache.clone().unwrap_or_default();
            if other_cache.max_size.is_some() {
                cache.max_size.clone_from(&other_cache.max_size);
            }
            if other_cache.eviction_threshold.is_some() {
                cache.eviction_threshold.clone_from(&other_cache.eviction_threshold);
            }
            if other_cache.per_repo_quota.is_some() {
                cache.per_repo_quota.clone_from(&other_cache.per_repo_quota);
            }
            if other_cache.tombstone_retention.is_some() {
                cache.tombstone_retention.clone_from(&other_cache.tombstone_retention);
            }
            self.cache = Some(cache);
        }
        if other.tracked_refs.is_some() {
            self.tracked_refs.clone_from(&other.tracked_refs);
        }
        if let Some(ref other_launcher) = other.local_vm_image_launcher {
            let mut launcher = self.local_vm_image_launcher.clone().unwrap_or_default();
            if other_launcher.enabled.is_some() {
                launcher.enabled = other_launcher.enabled;
            }
            if other_launcher.qemu_base_dir.is_some() {
                launcher.qemu_base_dir.clone_from(&other_launcher.qemu_base_dir);
            }
            self.local_vm_image_launcher = Some(launcher);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that cost weights are correctly loaded from a TOML config file
    /// representation. All three weights are explicitly set and the effective
    /// accessors return the configured values.
    #[test]
    fn test_config_cost_weights_from_file() {
        let toml_str = r#"
        [cost-weights]
        time = 2.0
        space = 0.5
        predictability = 3.0
        "#;
        let config: StartingPointConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.effective_cost_weight_time(), 2.0);
        assert_eq!(config.effective_cost_weight_space(), 0.5);
        assert_eq!(config.effective_cost_weight_predictability(), 3.0);
    }

    /// Simulates the config-core environment variable mapping by deserializing
    /// from JSON (the intermediate format used by config_core after env var
    /// expansion). Verifies that partially-set cost weights use defaults for
    /// unset fields.
    #[test]
    fn test_config_cost_weights_from_env() {
        // Simulate what config_core does: env vars are mapped to JSON paths.
        // AH_STARTING_POINT_COST_WEIGHTS_TIME=5.0 and
        // AH_STARTING_POINT_COST_WEIGHTS_SPACE=0.1 would produce this JSON.
        let json = serde_json::json!({
            "cost-weights": {
                "time": 5.0,
                "space": 0.1
            }
        });
        let config: StartingPointConfig = serde_json::from_value(json).unwrap();
        assert_eq!(config.effective_cost_weight_time(), 5.0);
        assert_eq!(config.effective_cost_weight_space(), 0.1);
        // predictability not set -> uses default 1.0
        assert_eq!(config.effective_cost_weight_predictability(), 1.0);
    }

    /// Verifies full config layering for the starting-point section.
    ///
    /// Tests that:
    /// 1. A base config can be fully parsed from TOML with all fields.
    /// 2. A partial override config (simulating env or CLI layer) correctly
    ///    overrides only the specified fields.
    /// 3. Unset fields in the override fall back to defaults.
    #[test]
    fn test_config_starting_point_layering() {
        // Base config (file)
        let base_toml = r#"
        mode = "auto"
        build-command = "make"
        max-age = "30d"
        include-untracked = false
        exclude = [".git", "node_modules"]
        [cost-weights]
        time = 1.0
        space = 1.0
        predictability = 1.0
        [cache]
        max-size = "10GiB"
        eviction-threshold = "8GiB"
        per-repo-quota = "5GiB"
        tombstone-retention = "7d"
        [local-vm-image-launcher]
        enabled = false
        qemu-base-dir = "/srv/ah/qemu"
        "#;
        let base: StartingPointConfig = toml::from_str(base_toml).unwrap();

        // Verify all fields parsed correctly
        assert_eq!(base.effective_mode(), "auto");
        assert_eq!(base.effective_build_command(), Some("make"));
        assert_eq!(base.max_age.as_deref(), Some("30d"));
        assert_eq!(base.include_untracked, Some(false));
        assert!(base.exclude.is_some());
        assert_eq!(base.effective_cost_weight_time(), 1.0);
        assert!(base.cache.is_some());
        let cache = base.cache.as_ref().unwrap();
        assert_eq!(cache.max_size.as_deref(), Some("10GiB"));
        assert_eq!(cache.eviction_threshold.as_deref(), Some("8GiB"));
        assert_eq!(cache.per_repo_quota.as_deref(), Some("5GiB"));
        assert_eq!(cache.tombstone_retention.as_deref(), Some("7d"));
        assert!(!base.local_vm_image_launcher_enabled());
        assert_eq!(
            base.local_vm_image_launcher_qemu_base_dir(),
            Some(Path::new("/srv/ah/qemu"))
        );

        // Override with partial config (simulating env/CLI layer)
        let override_json = serde_json::json!({
            "mode": "clean",
            "cost-weights": {
                "time": 5.0
            },
            "local-vm-image-launcher": {
                "enabled": true
            }
        });
        let override_cfg: StartingPointConfig = serde_json::from_value(override_json).unwrap();
        assert_eq!(override_cfg.effective_mode(), "clean");
        assert_eq!(override_cfg.effective_cost_weight_time(), 5.0);
        // Space and predictability fall back to defaults
        assert_eq!(override_cfg.effective_cost_weight_space(), 1.0);
        assert_eq!(override_cfg.effective_cost_weight_predictability(), 1.0);
        // Fields not in override are None
        assert!(override_cfg.build_command.is_none());
        assert!(override_cfg.local_vm_image_launcher_enabled());
    }

    /// Verifies that the default `StartingPointConfig` has all-None fields
    /// and effective accessors return the documented default values.
    #[test]
    fn test_starting_point_config_defaults() {
        let config = StartingPointConfig::default();
        assert_eq!(config.effective_mode(), "auto");
        assert_eq!(config.effective_build_command(), None);
        assert_eq!(config.effective_cost_weight_time(), 1.0);
        assert_eq!(config.effective_cost_weight_space(), 1.0);
        assert_eq!(config.effective_cost_weight_predictability(), 1.0);
        assert!(config.mode.is_none());
        assert!(config.cost_weights.is_none());
        assert!(config.cache.is_none());
        assert!(config.local_vm_image_launcher.is_none());
        assert!(!config.local_vm_image_launcher_enabled());
        assert!(config.local_vm_image_launcher_qemu_base_dir().is_none());
    }

    /// Verifies that merging configs applies cost weight overrides from the
    /// overlay while preserving unchanged base values.
    #[test]
    fn test_starting_point_config_merge() {
        let mut base = StartingPointConfig {
            mode: Some("auto".to_string()),
            build_command: Some("make".to_string()),
            cost_weights: Some(CostWeightsConfig {
                time: Some(1.0),
                space: Some(1.0),
                predictability: Some(1.0),
            }),
            local_vm_image_launcher: Some(LocalVmImageLauncherConfig {
                enabled: Some(false),
                qemu_base_dir: Some(PathBuf::from("/srv/ah/qemu")),
            }),
            ..Default::default()
        };

        let overlay = StartingPointConfig {
            mode: Some("clean".to_string()),
            cost_weights: Some(CostWeightsConfig {
                time: Some(5.0),
                ..Default::default()
            }),
            local_vm_image_launcher: Some(LocalVmImageLauncherConfig {
                enabled: Some(true),
                qemu_base_dir: None,
            }),
            ..Default::default()
        };

        base.merge(&overlay);

        assert_eq!(base.mode.as_deref(), Some("clean")); // Overridden
        assert_eq!(base.build_command.as_deref(), Some("make")); // Unchanged
        assert_eq!(base.effective_cost_weight_time(), 5.0); // Overridden
        assert_eq!(base.effective_cost_weight_space(), 1.0); // Unchanged
        assert_eq!(base.effective_cost_weight_predictability(), 1.0); // Unchanged
        assert!(base.local_vm_image_launcher_enabled()); // Overridden
        assert_eq!(
            base.local_vm_image_launcher_qemu_base_dir(),
            Some(Path::new("/srv/ah/qemu"))
        ); // Unchanged
    }

    /// Verifies that `StartingPointConfig` round-trips through JSON serialization
    /// and uses kebab-case field names.
    #[test]
    fn test_starting_point_config_serialization() {
        let config = StartingPointConfig {
            mode: Some("auto".to_string()),
            build_command: Some("cargo build".to_string()),
            max_age: Some("30d".to_string()),
            include_untracked: Some(false),
            exclude: Some(vec![".git".to_string(), "target".to_string()]),
            cost_weights: Some(CostWeightsConfig {
                time: Some(2.0),
                space: Some(0.5),
                predictability: Some(1.5),
            }),
            cache: Some(CacheConfig {
                max_size: Some("10GiB".to_string()),
                eviction_threshold: Some("8GiB".to_string()),
                per_repo_quota: Some("5GiB".to_string()),
                tombstone_retention: Some("7d".to_string()),
            }),
            tracked_refs: None,
            local_vm_image_launcher: Some(LocalVmImageLauncherConfig {
                enabled: Some(true),
                qemu_base_dir: Some(PathBuf::from("/srv/ah/qemu")),
            }),
        };

        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: StartingPointConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, parsed);

        // Verify kebab-case serialization
        assert!(json.contains("\"build-command\""));
        assert!(json.contains("\"max-age\""));
        assert!(json.contains("\"include-untracked\""));
        assert!(json.contains("\"cost-weights\""));
        assert!(json.contains("\"max-size\""));
        assert!(json.contains("\"eviction-threshold\""));
        assert!(json.contains("\"per-repo-quota\""));
        assert!(json.contains("\"tombstone-retention\""));
        assert!(json.contains("\"local-vm-image-launcher\""));
        assert!(json.contains("\"qemu-base-dir\""));
    }

    #[test]
    fn test_tracked_ref_config_toml_parsing() {
        let toml_str = r#"
            [[tracked-refs]]
            project = "agent-harbor"
            repo-url = "https://github.com/example/agent-harbor.git"
            ref = "refs/heads/main"
            refresh-cadence = "15m"
            stale-after = "2h"

            [tracked-refs.retention]
            keep-successful = 3
            max-age = "14d"
            retention-class = "cache"

            [[tracked-refs.execution-environments]]
            kind = "local-vm"
            name = "qemu-linux"
            os = "linux"
            arch = "x86_64"
            artifact-kind = "local-vm-image"
        "#;

        let config: StartingPointConfig = toml::from_str(toml_str).unwrap();
        let tracked = config.tracked_refs.as_ref().unwrap();
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].project, "agent-harbor");
        assert_eq!(tracked[0].ref_name, "refs/heads/main");
        assert_eq!(tracked[0].refresh_cadence.as_deref(), Some("15m"));
        assert_eq!(
            tracked[0].retention.as_ref().unwrap().keep_successful,
            Some(3)
        );
        assert_eq!(tracked[0].execution_environments.len(), 1);
        assert_eq!(
            tracked[0].execution_environments[0].artifact_kind,
            "local-vm-image"
        );
    }

    /// Verifies that `StartingPointConfig` parses correctly from TOML with
    /// kebab-case keys.
    #[test]
    fn test_starting_point_config_toml_parsing() {
        let toml_str = r#"
            mode = "clean"
            build-command = "make -j$(nproc)"
            max-age = "7d"
            include-untracked = true
            exclude = [".git", "node_modules", "target"]

            [cost-weights]
            time = 2.0
            space = 0.5
            predictability = 3.0

            [cache]
            max-size = "20GiB"
            eviction-threshold = "15GiB"
            per-repo-quota = "10GiB"
            tombstone-retention = "14d"
        "#;

        let config: StartingPointConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.mode.as_deref(), Some("clean"));
        assert_eq!(config.build_command.as_deref(), Some("make -j$(nproc)"));
        assert_eq!(config.max_age.as_deref(), Some("7d"));
        assert_eq!(config.include_untracked, Some(true));
        assert_eq!(
            config.exclude.as_ref().unwrap(),
            &vec![
                ".git".to_string(),
                "node_modules".to_string(),
                "target".to_string()
            ]
        );

        let cw = config.cost_weights.as_ref().unwrap();
        assert_eq!(cw.time, Some(2.0));
        assert_eq!(cw.space, Some(0.5));
        assert_eq!(cw.predictability, Some(3.0));

        let cache = config.cache.as_ref().unwrap();
        assert_eq!(cache.max_size.as_deref(), Some("20GiB"));
        assert_eq!(cache.eviction_threshold.as_deref(), Some("15GiB"));
        assert_eq!(cache.per_repo_quota.as_deref(), Some("10GiB"));
        assert_eq!(cache.tombstone_retention.as_deref(), Some("14d"));
    }

    /// Verifies that None fields are omitted from JSON serialization
    /// (skip_serializing_if = "Option::is_none").
    #[test]
    fn test_starting_point_config_none_omitted_from_json() {
        let config = StartingPointConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        // All fields are None, so the serialized JSON should be an empty object.
        assert_eq!(json, "{}");
    }
}
