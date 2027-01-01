// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox-related configuration types for Linux local sandboxing.
//!
//! This module defines the configuration schema for the sandbox subsystem as specified
//! in `specs/Sandboxing/Local-Sandboxing-on-Linux.md` Sections 13 & 26.
//!
//! # Configuration Keys
//!
//! All sandbox configuration keys are nested under the `sandbox` section in config files:
//!
//! ```toml
//! [sandbox]
//! mode = "dynamic"
//! debug = true
//! allow-network = false
//! ```
//!
//! Available keys:
//!
//! - `sandbox.mode` - Sandbox mode: `dynamic` or `static`
//! - `sandbox.debug` - Enable debugging/ptrace inside sandbox
//! - `sandbox.allow-network` - Enable internet egress via slirp4netns
//! - `sandbox.containers` - Allow rootless containers inside sandbox
//! - `sandbox.vm` - Allow VMs inside sandbox
//! - `sandbox.allow-kvm` - Expose /dev/kvm for VM acceleration
//! - `sandbox.rw-paths` - List of read-write path carve-outs
//! - `sandbox.overlay-paths` - List of overlay mount paths
//! - `sandbox.blacklist-paths` - List of blocked/hidden paths
//! - `sandbox.tmpfs-size` - Size limit for isolated `/tmp` tmpfs mount
//! - `sandbox.limits.*` - Resource limits (pids-max, memory-max, etc.)
//!
//! # Environment Variables
//!
//! Sandbox settings can be overridden via environment variables with the `AH_SANDBOX_` prefix:
//!
//! - `AH_SANDBOX_MODE` → `sandbox.mode`
//! - `AH_SANDBOX_DEBUG` → `sandbox.debug`
//! - `AH_SANDBOX_ALLOW_NETWORK` → `sandbox.allow-network`
//! - `AH_SANDBOX_CONTAINERS` → `sandbox.containers`
//! - `AH_SANDBOX_VM` → `sandbox.vm`
//! - `AH_SANDBOX_ALLOW_KVM` → `sandbox.allow-kvm`
//! - `AH_SANDBOX_TMPFS_SIZE` → `sandbox.tmpfs-size`
//! - `AH_SANDBOX_LIMITS_PIDS_MAX` → `sandbox.limits.pids-max`
//! - `AH_SANDBOX_LIMITS_MEMORY_MAX` → `sandbox.limits.memory-max`
//! - `AH_SANDBOX_LIMITS_MEMORY_HIGH` → `sandbox.limits.memory-high`
//! - `AH_SANDBOX_LIMITS_CPU_MAX` → `sandbox.limits.cpu-max`
//!
//! # Precedence
//!
//! Configuration values are resolved with the following precedence (highest first):
//!
//! 1. CLI flags (e.g., `--allow-network`)
//! 2. Environment variables (e.g., `AH_SANDBOX_ALLOW_NETWORK`)
//! 3. CLI config file (via `--config`)
//! 4. Repo-user config (`<repo>/.agents/config.local.toml`)
//! 5. Repo config (`<repo>/.agents/config.toml`)
//! 6. User config (`~/.config/agent-harbor/config.toml`)
//! 7. System config (`/etc/agent-harbor/config.toml`)

use serde::{Deserialize, Serialize};

/// Sandbox operating mode.
///
/// Determines how filesystem access control is handled within the sandbox.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    /// Dynamic mode: First access to a non-allowed path blocks; the supervisor
    /// prompts the human to approve/deny. Approvals can be persisted to policy stores.
    /// This is the default mode for interactive sessions.
    #[default]
    Dynamic,

    /// Static mode: Read-only view with configurable blacklist of sensitive directories
    /// and configurable set of writable overlays. No interactive gating; intended for
    /// trusted or non-interactive sessions.
    Static,
}

/// Resource limits for sandbox cgroups v2 integration.
///
/// These limits protect the host from runaway processes within the sandbox.
/// All limits are applied via the cgroup v2 interface.
///
/// `Default` leaves every key unset. Unset keys are resolved against the host
/// the sandbox runs on by [`crate::sandbox_defaults`], the one place that owns
/// the defaults (`specs/Configuration.md` § Host-relative resource defaults).
///
/// See `specs/Sandboxing/Local-Sandboxing-on-Linux.md` Section 11 for details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
// Configuration files: an unknown `[sandbox.limits]` key is a validation error
// (`specs/Sandboxing/Sandbox-Profile-Catalog.md`). Schema-only, so REST bodies
// that carry this type keep serde's lenient decoding.
#[schemars(deny_unknown_fields)]
pub struct SandboxLimits {
    /// Maximum number of processes (PIDs) allowed in the sandbox.
    ///
    /// Prevents fork-bomb attacks. Corresponds to cgroup v2 `pids.max`, which
    /// counts threads as well as processes.
    ///
    /// Default: 256 per available host CPU, at least 1024
    /// ([`crate::sandbox_defaults`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pids_max: Option<u32>,

    /// Maximum memory limit for the sandbox.
    ///
    /// When this limit is exceeded, the OOM killer is invoked.
    /// Corresponds to cgroup v2 `memory.max`.
    ///
    /// Accepts size suffixes: k, m, g (case-insensitive).
    ///
    /// Default: 80% of the host's memory ([`crate::sandbox_defaults`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_max: Option<String>,

    /// Memory high watermark for the sandbox.
    ///
    /// When exceeded, memory reclaim is triggered but processes are not killed.
    /// Corresponds to cgroup v2 `memory.high`.
    ///
    /// Accepts size suffixes: k, m, g (case-insensitive).
    ///
    /// Default: unset (no `memory.high`). With sandbox swap disabled, a
    /// `memory.high` below a build's working set throttles it
    /// ([`crate::sandbox_defaults`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_high: Option<String>,

    /// CPU quota and period for the sandbox.
    ///
    /// Format: "quota period" where quota is the maximum CPU time in microseconds
    /// allowed during each period (also in microseconds).
    /// Corresponds to cgroup v2 `cpu.max`.
    ///
    /// Example: "1600000 100000" means 1.6s of CPU time per 100ms period
    /// (16 CPUs' worth).
    ///
    /// Default: unset (no quota). CPU is shared between sessions by the
    /// proportional `cpu.weight` of each sandbox's scope, which never idles a
    /// core a build could use ([`crate::sandbox_defaults`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_max: Option<String>,

    /// I/O throttle settings for the sandbox.
    ///
    /// Format depends on the specific throttle type. Corresponds to cgroup v2 `io.max`.
    ///
    /// Example: "8:0 rbps=1048576 wbps=1048576" limits device 8:0 to 1MB/s read/write.
    ///
    /// Default: None (no I/O throttling)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_max: Option<String>,
}

/// Complete sandbox configuration.
///
/// This struct defines all configurable options for the Linux local sandbox.
/// It integrates with the layered configuration system and supports precedence
/// from system config through CLI flags.
///
/// See `specs/Sandboxing/Local-Sandboxing-on-Linux.md` Sections 13 & 26.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
// Configuration files: an unknown `[sandbox]` key is a validation error, not a
// silently ignored setting (`specs/Sandboxing/Sandbox-Profile-Catalog.md`;
// issues/2026-10-05-a-misspelled-configuration-key-is-silently-ignored.org).
// Schema-only, so REST bodies that carry this type keep serde's decoding.
#[schemars(deny_unknown_fields)]
pub struct SandboxConfig {
    /// Sandbox operating mode.
    ///
    /// - `dynamic`: Interactive read allow-list (default)
    /// - `static`: Read-only with blacklists, no interactive gating
    ///
    /// CLI: `--mode dynamic|static`
    /// Env: `AH_SANDBOX_MODE`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SandboxMode>,

    /// The **named, versioned** confinement profile this session runs under.
    ///
    /// Free-form on purpose: profiles are named artifacts with per-OS conformance
    /// evidence (`specs/Sandbox-Profiles.md`), so the set is open and an unknown
    /// name must be a *refusal at the gate that cares*, not a parse error that
    /// stops the whole config from loading.
    ///
    /// A third-party BYOS grant accepts exactly one value here —
    /// `third_party_native_minimal_v1` — and the generic modes above are rejected
    /// in its favour. See
    /// [`crate::policy_floor::THIRD_PARTY_SANDBOX_PROFILE`].
    ///
    /// Key: `sandbox.profile`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,

    /// Enable debugging/ptrace operations inside the sandbox.
    ///
    /// When enabled, allows debuggers like gdb to attach to processes within
    /// the sandbox. Debugging is scoped to sandbox processes only.
    ///
    /// CLI: `--debug` / `--no-debug`
    /// Env: `AH_SANDBOX_DEBUG`
    ///
    /// Default: true
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<bool>,

    /// Enable internet egress via slirp4netns.
    ///
    /// When disabled (default), the sandbox has loopback-only networking.
    /// When enabled, outbound internet access is provided via slirp4netns
    /// user-mode networking.
    ///
    /// CLI: `--allow-network`
    /// Env: `AH_SANDBOX_ALLOW_NETWORK`
    ///
    /// Default: false
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_network: Option<bool>,

    /// Allow rootless containers inside the sandbox.
    ///
    /// When enabled, provides `/dev/fuse` access, delegated cgroup subtree,
    /// and pre-allowed storage directories for rootless container runtimes
    /// like Podman.
    ///
    /// Note: The host Docker socket is never exposed, even with this enabled.
    ///
    /// CLI: `--containers`
    /// Env: `AH_SANDBOX_CONTAINERS`
    ///
    /// Default: true
    #[serde(skip_serializing_if = "Option::is_none")]
    pub containers: Option<bool>,

    /// Allow VMs inside the sandbox.
    ///
    /// When enabled, allows running VMs with QEMU user-mode networking.
    /// For hardware acceleration, also enable `allow-kvm`.
    ///
    /// CLI: `--vm`
    /// Env: `AH_SANDBOX_VM`
    ///
    /// Default: true
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm: Option<bool>,

    /// Expose /dev/kvm for VM hardware acceleration.
    ///
    /// Only effective when `vm` is also enabled. Increases kernel attack
    /// surface but provides significant performance improvements for VMs.
    ///
    /// CLI: `--allow-kvm`
    /// Env: `AH_SANDBOX_ALLOW_KVM`
    ///
    /// Default: false
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_kvm: Option<bool>,

    /// List of read-write path carve-outs.
    ///
    /// These paths are bind-mounted read-write into the sandbox, bypassing
    /// the default read-only sealing. Use for project directories and caches.
    ///
    /// CLI: `--rw <PATH>` (repeatable)
    /// Env: `AH_SANDBOX_RW_PATHS` (colon-separated)
    ///
    /// Default: [working directory, standard cache directories]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rw_paths: Vec<String>,

    /// List of overlay mount paths.
    ///
    /// These paths are mounted as overlayfs, allowing apparent writes that
    /// are persisted to a per-session upperdir. Useful for paths that need
    /// to appear writable but shouldn't modify the host.
    ///
    /// CLI: `--overlay <PATH>` (repeatable)
    /// Env: `AH_SANDBOX_OVERLAY_PATHS` (colon-separated)
    ///
    /// Default: []
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_paths: Vec<String>,

    /// List of blocked/hidden paths (for static mode).
    ///
    /// In static mode, these paths are inaccessible from within the sandbox:
    /// a directory is covered by an empty one and a file by an empty file, so
    /// nothing under it can be read. A sandbox mount inside a hidden path
    /// keeps its class: an `rw-paths` entry, an `ro-paths` entry or the
    /// workspace below a hidden directory stays reachable, readable and (for
    /// `rw-paths`) writable, while everything else under it is hidden
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`, "Path classes nested
    /// in a hidden path"). Typically used for sensitive directories like
    /// `.ssh`, `.gnupg`, etc.
    ///
    /// CLI: `--blacklist <PATH>` (repeatable; `ah sandbox` and `ah agent start`)
    /// Env: `AH_SANDBOX_BLACKLIST_PATHS` (colon-separated)
    ///
    /// A REST task's entries must be absolute and need `mode: static`; the
    /// dynamic posture hides nothing it names, so such a task is refused.
    ///
    /// Default: [~/.ssh, ~/.gnupg, cloud credential directories]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blacklist_paths: Vec<String>,

    /// List of read-only path carve-outs.
    ///
    /// Each path is bound read-only onto itself, sealed after the writable
    /// areas are opened, so nothing the sandboxed process runs can change it
    /// even where a writable area contains it. Below a `blacklist-paths`
    /// entry it stays readable while its siblings are hidden, which is how a
    /// session is shown one directory of a root that holds other sessions'
    /// data.
    ///
    /// CLI: `--mount-ro <PATH>` (repeatable; `ah agent start`)
    ///
    /// A REST task's entries must be absolute. Linux sandbox only.
    ///
    /// A per-launch setting, not a configuration-file key: below a hidden path
    /// a read-only carve-out re-exposes what the hiding covered, so a lower
    /// scope adding one would weaken a higher scope's `blacklist-paths`, which
    /// the monotonic policy lattice (`specs/Configuration.md`, security-critical
    /// keys) does not model. Left out of the configuration schema, a
    /// configuration file that sets it fails validation as an unknown key
    /// rather than being applied or silently ignored; REST bodies, decoded by
    /// serde, carry it.
    ///
    /// Default: []
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub ro_paths: Vec<String>,

    /// Size limit for isolated `/tmp` tmpfs mount.
    ///
    /// The sandbox mounts a private tmpfs at `/tmp` with this size limit.
    /// Accepts size suffixes: k, m, g (case-insensitive).
    /// Set to "0" to disable `/tmp` isolation.
    ///
    /// CLI: `--tmpfs-size <SIZE>`
    /// Env: `AH_SANDBOX_TMPFS_SIZE`
    ///
    /// Default: half of the resolved `limits.memory-max`
    /// ([`crate::sandbox_defaults`]). The tmpfs is charged to the sandbox's
    /// memory cgroup, so it never exceeds the sandbox's memory budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmpfs_size: Option<String>,

    /// Resource limits for the sandbox.
    ///
    /// Controls PIDs, memory, CPU, and I/O limits via cgroups v2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<SandboxLimits>,

    /// Policy for executable memory mappings (file-map-executable).
    /// Defaults to `allow` for developer compatibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mmap_exec_policy: Option<MmapExecPolicy>,

    /// Allowlisted executables for mmap when policy is deny-with-allowlist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mmap_exec_allowlist: Vec<String>,

    /// Allow the supervisor-mediated sandbox escape hatch (M22).
    ///
    /// When enabled (`true`), sandboxed processes can request to execute
    /// commands outside the sandbox via the supervisor protocol. Each escape
    /// request requires interactive authentication (no passwordless escalation)
    /// and is fully audited.
    ///
    /// When disabled (`false`), all escape requests are immediately denied.
    ///
    /// This is necessary because `NO_NEW_PRIVS` (M18) prevents `sudo` and all
    /// setuid binaries from working inside the sandbox. The escape hatch provides
    /// a controlled alternative for legitimate privilege escalation needs.
    ///
    /// CLI: `--no-escape` (to explicitly disable)
    /// Env: `AH_SANDBOX_ALLOW_ESCAPE`
    ///
    /// Default: true (for interactive sessions)
    ///
    /// See: <https://man7.org/linux/man-pages/man2/prctl.2.html> (PR_SET_NO_NEW_PRIVS)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_escape: Option<bool>,

    /// Mount the session's workspace read-only inside the sandbox.
    ///
    /// The workspace is bound read-only onto itself after the writable areas
    /// are opened (`readonly-bind-mounts`), so nothing the agent runs can
    /// change it; `rw-paths` outside it stay writable, which is where an
    /// agent that only reports writes its report. Meant for a session that
    /// reads a repository and changes nothing in it (an investigation). With
    /// `mode: static` (default-deny for writes) the agent then writes only to
    /// its `rw-paths`, the private `/tmp` and its own managed home.
    ///
    /// CLI: `--read-only-workspace`
    ///
    /// Default: false
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_workspace: Option<bool>,

    /// Configurable sudo broker settings for this session.
    ///
    /// When present and armed (either `allow-dynamic = true` or a non-empty
    /// `allowed-commands`), a per-session sudo broker is armed for the agent so
    /// privileged `sudo` invocations are policy-checked and (optionally)
    /// surfaced for human approval. See
    /// `specs/Sandboxing/Sudo-Broker.md`.
    ///
    /// All fields are optional and default to "sudo disabled", preserving the
    /// current behavior when the section is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sudo: Option<crate::sudo::SudoConfig>,
}

impl SandboxConfig {
    /// Create a new SandboxConfig with all default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the effective sandbox mode, using the default if not configured.
    pub fn effective_mode(&self) -> SandboxMode {
        self.mode.unwrap_or_default()
    }

    /// Get the effective debug setting, using the default (true) if not configured.
    pub fn effective_debug(&self) -> bool {
        self.debug.unwrap_or(true)
    }

    /// Get the effective allow-network setting, using the default (false) if not configured.
    pub fn effective_allow_network(&self) -> bool {
        self.allow_network.unwrap_or(false)
    }

    /// Get the effective containers setting, using the default (true) if not configured.
    pub fn effective_containers(&self) -> bool {
        self.containers.unwrap_or(true)
    }

    /// Get the effective VM setting, using the default (true) if not configured.
    pub fn effective_vm(&self) -> bool {
        self.vm.unwrap_or(true)
    }

    /// Get the effective allow-kvm setting, using the default (false) if not configured.
    pub fn effective_allow_kvm(&self) -> bool {
        self.allow_kvm.unwrap_or(false)
    }

    /// The configured resource limits (unset keys stay unset). Launch paths
    /// resolve unset keys against the host with
    /// [`crate::sandbox_defaults::resolve_sandbox_config_for_host`] first.
    pub fn effective_limits(&self) -> SandboxLimits {
        self.limits.clone().unwrap_or_default()
    }

    /// Get the effective allow-escape setting, using the default (true) if not configured.
    ///
    /// The escape hatch is enabled by default for interactive sessions, since
    /// `NO_NEW_PRIVS` blocks `sudo` and all setuid binaries inside the sandbox.
    pub fn effective_allow_escape(&self) -> bool {
        self.allow_escape.unwrap_or(true)
    }

    /// Effective exec mmap policy (default: allow).
    pub fn effective_mmap_exec_policy(&self) -> MmapExecPolicy {
        self.mmap_exec_policy.unwrap_or_default()
    }

    /// Effective exec mmap allowlist.
    pub fn effective_mmap_exec_allowlist(&self) -> Vec<String> {
        self.mmap_exec_allowlist.clone()
    }

    /// Whether the embedded sudo broker config arms the broker. Returns `false`
    /// when no `[sudo]` section is present or it is disarmed.
    pub fn sudo_armed(&self) -> bool {
        self.sudo.as_ref().is_some_and(|s| s.is_armed())
    }

    /// Merge another config into this one, with the other config taking precedence.
    ///
    /// Only non-None values from `other` are applied. This is used for config
    /// layer merging where higher-precedence layers override lower ones.
    pub fn merge(&mut self, other: &SandboxConfig) {
        if other.profile.is_some() {
            self.profile = other.profile.clone();
        }
        if other.mode.is_some() {
            self.mode = other.mode;
        }
        if other.debug.is_some() {
            self.debug = other.debug;
        }
        if other.allow_network.is_some() {
            self.allow_network = other.allow_network;
        }
        if other.containers.is_some() {
            self.containers = other.containers;
        }
        if other.vm.is_some() {
            self.vm = other.vm;
        }
        if other.allow_kvm.is_some() {
            self.allow_kvm = other.allow_kvm;
        }
        if !other.rw_paths.is_empty() {
            self.rw_paths = other.rw_paths.clone();
        }
        if !other.overlay_paths.is_empty() {
            self.overlay_paths = other.overlay_paths.clone();
        }
        if !other.blacklist_paths.is_empty() {
            self.blacklist_paths = other.blacklist_paths.clone();
        }
        if other.tmpfs_size.is_some() {
            self.tmpfs_size = other.tmpfs_size.clone();
        }
        if let Some(ref other_limits) = other.limits {
            let mut limits = self.limits.clone().unwrap_or_default();
            if other_limits.pids_max.is_some() {
                limits.pids_max = other_limits.pids_max;
            }
            if other_limits.memory_max.is_some() {
                limits.memory_max = other_limits.memory_max.clone();
            }
            if other_limits.memory_high.is_some() {
                limits.memory_high = other_limits.memory_high.clone();
            }
            if other_limits.cpu_max.is_some() {
                limits.cpu_max = other_limits.cpu_max.clone();
            }
            if other_limits.io_max.is_some() {
                limits.io_max = other_limits.io_max.clone();
            }
            self.limits = Some(limits);
        }
        if other.mmap_exec_policy.is_some() {
            self.mmap_exec_policy = other.mmap_exec_policy;
        }
        if !other.mmap_exec_allowlist.is_empty() {
            self.mmap_exec_allowlist = other.mmap_exec_allowlist.clone();
        }
        if other.allow_escape.is_some() {
            self.allow_escape = other.allow_escape;
        }
        if other.read_only_workspace.is_some() {
            self.read_only_workspace = other.read_only_workspace;
        }
        if let Some(ref other_sudo) = other.sudo {
            let mut sudo = self.sudo.clone().unwrap_or_default();
            sudo.merge(other_sudo);
            self.sudo = Some(sudo);
        }
    }

    /// Validate the configuration, returning an error if any values are invalid.
    pub fn validate(&self) -> Result<(), SandboxConfigError> {
        // Validate tmpfs_size format
        if let Some(ref size) = self.tmpfs_size {
            validate_size_string(size).map_err(|e| SandboxConfigError::InvalidTmpfsSize {
                value: size.clone(),
                reason: e,
            })?;
        }

        // Validate limits
        if let Some(ref limits) = self.limits {
            if let Some(ref memory_max) = limits.memory_max {
                validate_size_string(memory_max).map_err(|e| {
                    SandboxConfigError::InvalidMemoryMax {
                        value: memory_max.clone(),
                        reason: e,
                    }
                })?;
            }
            if let Some(ref memory_high) = limits.memory_high {
                validate_size_string(memory_high).map_err(|e| {
                    SandboxConfigError::InvalidMemoryHigh {
                        value: memory_high.clone(),
                        reason: e,
                    }
                })?;
            }
            if let Some(ref cpu_max) = limits.cpu_max {
                validate_cpu_max(cpu_max).map_err(|e| SandboxConfigError::InvalidCpuMax {
                    value: cpu_max.clone(),
                    reason: e,
                })?;
            }
        }

        // Validate that allow-kvm is only set if vm is also set
        if self.allow_kvm == Some(true) && self.vm != Some(true) {
            return Err(SandboxConfigError::AllowKvmRequiresVm);
        }

        if let Some(MmapExecPolicy::DenyWithAllowlist) = self.mmap_exec_policy {
            for path in &self.mmap_exec_allowlist {
                if !std::path::Path::new(path).is_absolute() {
                    return Err(SandboxConfigError::InvalidMmapExecAllowlistPath {
                        value: path.clone(),
                    });
                }
            }
        }

        Ok(())
    }
}

/// Stable sandbox limits for tests and fixtures that should not inherit
/// production defaults.
///
/// Tests should use this helper when they need a sandbox configuration but do
/// not intend to exercise production default policy. Every resource-limit field
/// is explicit so a default-policy change cannot silently alter fixture behavior.
pub fn stable_test_sandbox_limits() -> SandboxLimits {
    SandboxLimits {
        pids_max: Some(1024),
        memory_max: Some("2G".to_string()),
        memory_high: Some("1G".to_string()),
        cpu_max: Some("80000 100000".to_string()),
        io_max: Some("8:0 rbps=1048576 wbps=1048576".to_string()),
    }
}

/// Stable sandbox configuration for tests and fixture builders.
///
/// This deliberately spells out all policy toggles and resource limits instead
/// of relying on [`SandboxConfig::default`]. Adjust individual fields in tests
/// after constructing this value when the test case needs a specific override.
pub fn stable_test_sandbox_config() -> SandboxConfig {
    SandboxConfig {
        mode: Some(SandboxMode::Dynamic),
        // No named confinement profile: this fixture is a *trusted-local*
        // baseline, and `third_party_native_minimal_v1` is exactly what a
        // third-party grant requires. Naming it here would make every fixture
        // built on this one satisfy the third-party floor by accident.
        profile: None,
        debug: Some(true),
        allow_network: Some(false),
        containers: Some(false),
        vm: Some(false),
        allow_kvm: Some(false),
        rw_paths: Vec::new(),
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        tmpfs_size: Some("256m".to_string()),
        limits: Some(stable_test_sandbox_limits()),
        mmap_exec_policy: Some(MmapExecPolicy::Allow),
        mmap_exec_allowlist: Vec::new(),
        allow_escape: Some(true),
        sudo: None,
        read_only_workspace: None,
        ro_paths: Vec::new(),
    }
}

/// Policy for executable mmap handling.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, Default,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum MmapExecPolicy {
    /// Allow executable mmaps globally (default for developer compatibility).
    #[default]
    Allow,
    /// Deny by default, but allow specific executables via allowlist.
    DenyWithAllowlist,
    /// Deny executable mmaps entirely.
    Deny,
}

/// Errors that can occur during sandbox configuration validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxConfigError {
    /// Invalid tmpfs-size value
    InvalidTmpfsSize { value: String, reason: String },
    /// Invalid memory-max value
    InvalidMemoryMax { value: String, reason: String },
    /// Invalid memory-high value
    InvalidMemoryHigh { value: String, reason: String },
    /// Invalid cpu-max value
    InvalidCpuMax { value: String, reason: String },
    /// allow-kvm requires vm to be enabled
    AllowKvmRequiresVm,
    /// mmap allowlist entry must be absolute
    InvalidMmapExecAllowlistPath { value: String },
}

impl std::fmt::Display for SandboxConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTmpfsSize { value, reason } => {
                write!(f, "Invalid tmpfs-size '{}': {}", value, reason)
            }
            Self::InvalidMemoryMax { value, reason } => {
                write!(f, "Invalid memory-max '{}': {}", value, reason)
            }
            Self::InvalidMemoryHigh { value, reason } => {
                write!(f, "Invalid memory-high '{}': {}", value, reason)
            }
            Self::InvalidCpuMax { value, reason } => {
                write!(f, "Invalid cpu-max '{}': {}", value, reason)
            }
            Self::AllowKvmRequiresVm => {
                write!(f, "allow-kvm requires vm to be enabled")
            }
            Self::InvalidMmapExecAllowlistPath { value } => {
                write!(f, "mmap-exec allowlist entry must be absolute: {}", value)
            }
        }
    }
}

impl std::error::Error for SandboxConfigError {}

/// Validate a size string (e.g., "256m", "2G", "1024k").
fn validate_size_string(s: &str) -> Result<(), String> {
    if s == "0" {
        return Ok(());
    }

    if s.is_empty() {
        return Err("size cannot be empty".to_string());
    }

    let s_lower = s.to_lowercase();

    // Check for valid suffix
    let (num_part, suffix) = if s_lower.ends_with('g') {
        (&s[..s.len() - 1], Some('g'))
    } else if s_lower.ends_with('m') {
        (&s[..s.len() - 1], Some('m'))
    } else if s_lower.ends_with('k') {
        (&s[..s.len() - 1], Some('k'))
    } else {
        (s, None)
    };

    // Parse the numeric part
    let _: u64 = num_part
        .parse()
        .map_err(|_| format!("invalid number '{}' in size string", num_part))?;

    if suffix.is_none() && !s.chars().all(|c| c.is_ascii_digit()) {
        return Err("size must be a number with optional k/m/g suffix".to_string());
    }

    Ok(())
}

/// Validate a cpu.max string (e.g., "80000 100000").
fn validate_cpu_max(s: &str) -> Result<(), String> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() != 2 {
        return Err("cpu-max must be in format 'quota period' (e.g., '80000 100000')".to_string());
    }

    let _quota: u64 = parts[0]
        .parse()
        .map_err(|_| format!("invalid quota '{}' in cpu-max", parts[0]))?;
    let _period: u64 = parts[1]
        .parse()
        .map_err(|_| format!("invalid period '{}' in cpu-max", parts[1]))?;

    Ok(())
}

/// Why a `blacklist-paths` or `ro-paths` entry cannot be applied, or `None`.
///
/// The entry names a host path the sandbox hides or binds read-only, so it must
/// mean one directory whatever the launcher's working directory or `HOME`:
/// absolute, without a `.` or `..` component (which could name a directory
/// other than the one the caller checked), and not `/` itself (hiding the root
/// would hide everything, and binding it read-only is the static posture's
/// default already). A `~` is not expanded: the sandboxed process's home is a
/// managed directory, not the caller's, so `~/.ssh` would not name what the
/// caller meant.
pub fn sandbox_path_entry_problem(key: &str, entry: &str) -> Option<String> {
    let path = std::path::Path::new(entry);
    if entry.is_empty() || entry.contains('\0') {
        return Some(format!(
            "sandbox.{key}: an entry is empty or holds a NUL byte"
        ));
    }
    if !path.is_absolute() {
        return Some(format!(
            "sandbox.{key}: '{entry}' is not an absolute path (a '~' is not expanded)"
        ));
    }
    if path.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) || entry.split('/').any(|segment| segment == "." || segment == "..")
    {
        return Some(format!(
            "sandbox.{key}: '{entry}' has a '.' or '..' component"
        ));
    }
    if path.parent().is_none() {
        return Some(format!("sandbox.{key}: '{entry}' names the root directory"));
    }
    None
}

/// What would apply a launch's `blacklist-paths` and `overlay-paths`, for
/// [`path_lists_refusal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathListLauncher {
    /// The Linux local sandbox in this mode. Only the static mode mounts the
    /// two lists (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1).
    Linux(SandboxMode),
    /// `ah sandbox` on Windows, whose AgentHarborFS providers apply the two
    /// lists in either mode. `true` when the launch names one of them.
    WindowsAgentHarborFs(bool),
    /// A launch that applies neither list in any mode: named for the message.
    Neither(&'static str),
}

impl PathListLauncher {
    /// The local sandbox an agent is launched in on this host.
    pub const fn of_this_host(mode: SandboxMode) -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux(mode)
        } else {
            Self::Neither("the sandbox of this platform")
        }
    }
}

/// Why a launch is refused for the places its settings hide
/// (`blacklist-paths`, `--blacklist`) or overlay (`overlay-paths`,
/// `--overlay`), or `None`: the refused key (the first of the two) and the
/// message, which names each refused setting, its entries and the mode that
/// applies them.
///
/// This is the one rule for every way a launch is described: the command line
/// asks it with the resolved settings, whichever layer set them, and the
/// server with a request's. An empty list asks for nothing and is no refusal.
pub fn path_lists_refusal(
    launcher: PathListLauncher,
    blacklist: &[String],
    overlay: &[String],
) -> Option<(&'static str, String)> {
    let refused: Vec<(&'static str, &[String])> =
        [("blacklist-paths", blacklist), ("overlay-paths", overlay)]
            .into_iter()
            .filter(|(_, entries)| !entries.is_empty())
            .collect();
    let (key, _) = *refused.first()?;
    let (by, instead) = match launcher {
        PathListLauncher::Linux(SandboxMode::Static)
        | PathListLauncher::WindowsAgentHarborFs(true) => return None,
        PathListLauncher::Linux(SandboxMode::Dynamic) => (
            "the dynamic sandbox mode",
            "Select the static mode (sandbox.mode = \"static\"; `--mode static` for ah sandbox, \
             `--sandbox-mode static` for an agent), which does",
        ),
        PathListLauncher::WindowsAgentHarborFs(false) => (
            "this workspace provider",
            "Name an AgentHarborFS provider (`--fs-snapshots agentharborfs`), which does in both \
             modes",
        ),
        PathListLauncher::Neither(what) => (
            what,
            "The static mode of the Linux sandbox does; no mode does here",
        ),
    };
    let settings = if refused.len() == 1 {
        "that setting"
    } else {
        "those settings"
    };
    let named: Vec<String> = refused
        .into_iter()
        .map(|(key, entries)| {
            let entries: Vec<String> = entries.iter().map(|entry| format!("{entry:?}")).collect();
            format!("sandbox.{key} names {}", entries.join(", "))
        })
        .collect();
    Some((
        key,
        format!(
            "{}, and {by} does not apply {settings}. {instead}. Or remove the entry where it was \
             set",
            named.join("; ")
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule for the two path lists: what applies them takes them, what
    /// does not is refused with the setting, every entry and the mode that
    /// applies it, and an empty list asks for nothing anywhere.
    #[test]
    fn a_path_list_is_refused_where_the_launch_does_not_apply_it() {
        let list = |entries: &[&str]| entries.iter().map(|e| e.to_string()).collect::<Vec<_>>();
        let (none, two) = (list(&[]), list(&["/srv/one", "/srv/two"]));
        let refusing = [
            (
                PathListLauncher::Linux(SandboxMode::Dynamic),
                "the static mode",
            ),
            (
                PathListLauncher::WindowsAgentHarborFs(false),
                "--fs-snapshots agentharborfs",
            ),
            (
                PathListLauncher::Neither("the made-up sandbox"),
                "static mode of the Linux sandbox",
            ),
        ];
        for (launcher, instead) in refusing {
            for (key, blacklist, overlay) in [
                ("blacklist-paths", &two, &none),
                ("overlay-paths", &none, &two),
            ] {
                let (refused, why) = path_lists_refusal(launcher, blacklist, overlay)
                    .unwrap_or_else(|| panic!("{launcher:?} must refuse {key}"));
                assert_eq!(refused, key);
                for part in [
                    format!("sandbox.{key} names"),
                    "\"/srv/one\", \"/srv/two\"".to_string(),
                    instead.to_string(),
                ] {
                    assert!(why.contains(&part), "{part:?} missing: {why}");
                }
            }
            let (_, both) = path_lists_refusal(launcher, &two, &two).expect("both are set");
            for key in ["blacklist-paths", "overlay-paths"] {
                assert!(
                    both.contains(&format!("sandbox.{key} names \"/srv/one\"")),
                    "both lists are set, {key} is not named: {both}"
                );
            }
            assert_eq!(
                path_lists_refusal(launcher, &none, &none),
                None,
                "{launcher:?}: an empty list asks for nothing"
            );
        }
        for launcher in [
            PathListLauncher::Linux(SandboxMode::Static),
            PathListLauncher::WindowsAgentHarborFs(true),
        ] {
            assert_eq!(
                path_lists_refusal(launcher, &two, &two),
                None,
                "{launcher:?} applies both"
            );
        }
    }

    /// Each form that could name another directory than the one written is
    /// refused, with the key and the entry named; plain absolute paths pass.
    #[test]
    fn a_sandbox_path_entry_must_name_one_absolute_directory() {
        for entry in [
            "",
            "~/.ssh",
            "relative/dir",
            "/a/../b",
            "/a/./b",
            "/",
            "/a\0b",
        ] {
            let problem = sandbox_path_entry_problem("blacklist-paths", entry)
                .unwrap_or_else(|| panic!("{entry:?} must be refused"));
            assert!(problem.starts_with("sandbox.blacklist-paths:"), "{problem}");
        }
        for entry in ["/home/user", "/srv/traces/0f3e", "/a/b..c/d"] {
            assert_eq!(
                sandbox_path_entry_problem("ro-paths", entry),
                None,
                "{entry}"
            );
        }
    }

    /// Verifies that the default sandbox mode is `Dynamic`.
    #[test]
    fn test_sandbox_mode_default() {
        assert_eq!(SandboxMode::default(), SandboxMode::Dynamic);
    }

    /// `SandboxLimits::default` leaves every key unset: the defaults are
    /// host-relative and resolved by `sandbox_defaults`, not baked in here.
    #[test]
    fn test_sandbox_limits_default() {
        let limits = SandboxLimits::default();
        assert_eq!(limits.pids_max, None);
        assert_eq!(limits.memory_max, None);
        assert_eq!(limits.memory_high, None);
        assert_eq!(limits.cpu_max, None);
        assert_eq!(limits.io_max, None);
    }

    /// Verifies that effective_* methods return documented default values when no explicit config is set.
    #[test]
    fn test_sandbox_config_effective_values() {
        let config = SandboxConfig::default();
        assert_eq!(config.effective_mode(), SandboxMode::Dynamic);
        assert!(config.effective_debug());
        assert!(!config.effective_allow_network());
        assert!(config.effective_containers());
        assert!(config.effective_vm());
        assert!(!config.effective_allow_kvm());
        assert_eq!(config.tmpfs_size, None);
    }

    /// Verifies the shared fixture helper specifies every sandbox policy field
    /// that tests should keep independent from production defaults.
    #[test]
    fn test_sandbox_fixtures_specify_all_policy_fields() {
        let config = stable_test_sandbox_config();

        assert!(config.mode.is_some());
        assert!(config.debug.is_some());
        assert!(config.allow_network.is_some());
        assert!(config.containers.is_some());
        assert!(config.vm.is_some());
        assert!(config.allow_kvm.is_some());
        assert!(config.tmpfs_size.is_some());
        assert!(config.mmap_exec_policy.is_some());
        assert!(config.allow_escape.is_some());

        let limits = config.limits.as_ref().expect("stable fixture limits");
        assert!(limits.pids_max.is_some());
        assert!(limits.memory_max.is_some());
        assert!(limits.memory_high.is_some());
        assert!(limits.cpu_max.is_some());
        assert!(limits.io_max.is_some());
        config.validate().expect("stable sandbox fixture is valid");

        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().and_then(std::path::Path::parent).expect("repo root");
        let fixture_files = [
            "crates/ah-agents/src/terminal_executor.rs",
            "crates/ah-agents/tests/sandbox_integration_tests.rs",
            "tests/e2e-tests/acp-client-runs-scenario/src/rest_task_harness.rs",
            "tests/e2e-tests/acp-client-runs-scenario/src/test_filesystem_detection.rs",
            "tests/e2e-tests/acp-client-runs-scenario/tests/rest_api_sandbox_matrix.rs",
        ];

        let mut violations = Vec::new();
        for fixture_file in fixture_files {
            let path = repo_root.join(fixture_file);
            let contents = std::fs::read_to_string(&path).unwrap_or_else(|err| {
                panic!(
                    "failed to read sandbox fixture audit target {}: {err}",
                    path.display()
                )
            });
            let mut inside_sandbox_literal = false;
            for (line_index, line) in contents.lines().enumerate() {
                if line.contains("SandboxConfig {") {
                    inside_sandbox_literal = true;
                }

                if line.contains("SandboxConfig::default()")
                    || line.contains("..SandboxConfig::default()")
                    || (inside_sandbox_literal && line.contains("..Default::default()"))
                {
                    violations.push(format!("{}:{}", fixture_file, line_index + 1));
                }

                if inside_sandbox_literal && line.trim_start().starts_with('}') {
                    inside_sandbox_literal = false;
                }
            }
        }

        assert!(
            violations.is_empty(),
            "sandbox fixtures must use stable_test_sandbox_config() instead of production defaults: {violations:?}"
        );
    }

    /// Verifies that merging configs applies overrides from the overlay while preserving unchanged base values.
    #[test]
    fn test_sandbox_config_merge() {
        let mut base = SandboxConfig {
            mode: Some(SandboxMode::Dynamic),
            debug: Some(true),
            allow_network: Some(false),
            ..Default::default()
        };

        let overlay = SandboxConfig {
            mode: Some(SandboxMode::Static),
            allow_network: Some(true),
            containers: Some(true),
            ..Default::default()
        };

        base.merge(&overlay);

        assert_eq!(base.mode, Some(SandboxMode::Static));
        assert_eq!(base.debug, Some(true)); // Unchanged
        assert_eq!(base.allow_network, Some(true)); // Overridden
        assert_eq!(base.containers, Some(true)); // Added
    }

    /// Verifies that merging SandboxLimits overrides individual fields while preserving unchanged ones.
    #[test]
    fn test_sandbox_config_merge_limits() {
        let mut base = SandboxConfig {
            limits: Some(SandboxLimits {
                pids_max: Some(512),
                memory_max: Some("1G".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        // Create overlay with explicit None values for fields we don't want to override
        let overlay = SandboxConfig {
            limits: Some(SandboxLimits {
                pids_max: Some(2048),
                cpu_max: Some("50000 100000".to_string()),
                memory_max: None,  // Don't override memory_max
                memory_high: None, // Don't override memory_high
                io_max: None,      // Don't override io_max
            }),
            ..Default::default()
        };

        base.merge(&overlay);

        let limits = base.limits.unwrap();
        assert_eq!(limits.pids_max, Some(2048)); // Overridden
        assert_eq!(limits.memory_max, Some("1G".to_string())); // Unchanged
        assert_eq!(limits.cpu_max, Some("50000 100000".to_string())); // Added
    }

    /// Verifies that size strings with valid suffixes (k, m, g) and bare numbers are accepted,
    /// while empty strings and invalid suffixes are rejected.
    #[test]
    fn test_validate_size_string() {
        assert!(validate_size_string("256m").is_ok());
        assert!(validate_size_string("2G").is_ok());
        assert!(validate_size_string("1024k").is_ok());
        assert!(validate_size_string("1024").is_ok());
        assert!(validate_size_string("0").is_ok());

        assert!(validate_size_string("").is_err());
        assert!(validate_size_string("abc").is_err());
        assert!(validate_size_string("256x").is_err());
    }

    /// Verifies that cpu-max strings in "quota period" format are accepted,
    /// while malformed strings (missing period, non-numeric values) are rejected.
    #[test]
    fn test_validate_cpu_max() {
        assert!(validate_cpu_max("80000 100000").is_ok());
        assert!(validate_cpu_max("50000 100000").is_ok());

        assert!(validate_cpu_max("80000").is_err());
        assert!(validate_cpu_max("abc 100000").is_err());
        assert!(validate_cpu_max("80000 abc").is_err());
    }

    /// Verifies that `SandboxConfig::validate` accepts valid configs and rejects
    /// invalid tmpfs sizes and allow-kvm without vm enabled.
    #[test]
    fn test_sandbox_config_validate() {
        let valid = SandboxConfig {
            tmpfs_size: Some("256m".to_string()),
            limits: Some(SandboxLimits {
                memory_max: Some("2G".to_string()),
                cpu_max: Some("80000 100000".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(valid.validate().is_ok());

        let invalid_tmpfs = SandboxConfig {
            tmpfs_size: Some("invalid".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            invalid_tmpfs.validate(),
            Err(SandboxConfigError::InvalidTmpfsSize { .. })
        ));

        let allow_kvm_without_vm = SandboxConfig {
            allow_kvm: Some(true),
            vm: Some(false),
            ..Default::default()
        };
        assert!(matches!(
            allow_kvm_without_vm.validate(),
            Err(SandboxConfigError::AllowKvmRequiresVm)
        ));
    }

    /// Verifies that `SandboxMode` serializes to kebab-case JSON strings and deserializes correctly.
    #[test]
    fn test_sandbox_mode_serialization() {
        let dynamic = SandboxMode::Dynamic;
        let json = serde_json::to_string(&dynamic).unwrap();
        assert_eq!(json, "\"dynamic\"");

        let static_mode = SandboxMode::Static;
        let json = serde_json::to_string(&static_mode).unwrap();
        assert_eq!(json, "\"static\"");

        let parsed: SandboxMode = serde_json::from_str("\"dynamic\"").unwrap();
        assert_eq!(parsed, SandboxMode::Dynamic);
    }

    /// Verifies that `SandboxConfig` round-trips through JSON serialization and uses kebab-case field names.
    #[test]
    fn test_sandbox_config_serialization() {
        let config = SandboxConfig {
            mode: Some(SandboxMode::Static),
            profile: Some(crate::policy_floor::THIRD_PARTY_SANDBOX_PROFILE.to_string()),
            debug: Some(false),
            allow_network: Some(true),
            containers: Some(true),
            vm: Some(true),
            allow_kvm: Some(true),
            rw_paths: vec!["/home/user/project".to_string()],
            overlay_paths: vec!["/usr/local".to_string()],
            blacklist_paths: vec!["/home/user/.ssh".to_string()],
            ro_paths: Vec::new(),
            tmpfs_size: Some("512m".to_string()),
            mmap_exec_policy: Some(MmapExecPolicy::Allow),
            mmap_exec_allowlist: Vec::new(),
            limits: Some(SandboxLimits {
                pids_max: Some(2048),
                memory_max: Some("4G".to_string()),
                memory_high: Some("2G".to_string()),
                cpu_max: Some("160000 100000".to_string()),
                io_max: Some("8:0 rbps=1048576".to_string()),
            }),
            allow_escape: Some(true),
            sudo: None,
            read_only_workspace: None,
        };

        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: SandboxConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, parsed);

        // Verify kebab-case serialization
        assert!(json.contains("\"allow-network\""));
        assert!(json.contains("\"allow-kvm\""));
        assert!(json.contains("\"rw-paths\""));
        assert!(json.contains("\"overlay-paths\""));
        assert!(json.contains("\"blacklist-paths\""));
        assert!(json.contains("\"tmpfs-size\""));
        assert!(json.contains("\"pids-max\""));
        assert!(json.contains("\"memory-max\""));
        assert!(json.contains("\"memory-high\""));
        assert!(json.contains("\"cpu-max\""));
        assert!(json.contains("\"io-max\""));
        assert!(json.contains("\"allow-escape\""));
        // TPWI M17: the named confinement profile is one word, so it has no
        // kebab-case hazard — but it must survive the round-trip *by value*, and
        // the exact spelling is what the third-party floor compares against.
        assert!(json.contains("\"profile\""));
        assert_eq!(
            parsed.profile.as_deref(),
            Some(crate::policy_floor::THIRD_PARTY_SANDBOX_PROFILE)
        );
    }

    /// Verifies that `SandboxConfig` parses correctly from TOML with kebab-case keys.
    #[test]
    fn test_sandbox_config_toml_parsing() {
        let toml_str = r#"
            mode = "static"
            debug = false
            allow-network = true
            containers = false
            tmpfs-size = "512m"
            rw-paths = ["/home/user/project"]

            [limits]
            pids-max = 2048
            memory-max = "4G"
        "#;

        let config: SandboxConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.mode, Some(SandboxMode::Static));
        assert_eq!(config.debug, Some(false));
        assert_eq!(config.allow_network, Some(true));
        assert_eq!(config.containers, Some(false));
        assert_eq!(config.tmpfs_size, Some("512m".to_string()));
        assert_eq!(config.rw_paths, vec!["/home/user/project".to_string()]);

        let limits = config.limits.unwrap();
        assert_eq!(limits.pids_max, Some(2048));
        assert_eq!(limits.memory_max, Some("4G".to_string()));
    }

    // =========================================================================
    // allow_escape config tests (M22)
    // =========================================================================

    /// Verifies that effective_allow_escape defaults to true (interactive sessions).
    #[test]
    fn test_allow_escape_default_is_true() {
        let config = SandboxConfig::default();
        assert!(
            config.effective_allow_escape(),
            "Default allow_escape should be true for interactive sessions"
        );
        assert!(
            config.allow_escape.is_none(),
            "allow_escape should be None by default (not explicitly set)"
        );
    }

    /// Verifies that allow_escape can be explicitly set to false.
    #[test]
    fn test_allow_escape_explicit_false() {
        let config = SandboxConfig {
            allow_escape: Some(false),
            ..Default::default()
        };
        assert!(
            !config.effective_allow_escape(),
            "Explicit false should disable escape"
        );
    }

    /// Verifies that allow_escape can be explicitly set to true.
    #[test]
    fn test_allow_escape_explicit_true() {
        let config = SandboxConfig {
            allow_escape: Some(true),
            ..Default::default()
        };
        assert!(
            config.effective_allow_escape(),
            "Explicit true should enable escape"
        );
    }

    /// Verifies that merging respects allow_escape from the overlay config.
    #[test]
    fn test_allow_escape_merge() {
        // Base has escape enabled, overlay disables it
        let mut base = SandboxConfig {
            allow_escape: Some(true),
            ..Default::default()
        };
        let overlay = SandboxConfig {
            allow_escape: Some(false),
            ..Default::default()
        };
        base.merge(&overlay);
        assert_eq!(
            base.allow_escape,
            Some(false),
            "Overlay should override base"
        );

        // Base has escape disabled, overlay with None should not change it
        let mut base = SandboxConfig {
            allow_escape: Some(false),
            ..Default::default()
        };
        let overlay = SandboxConfig::default();
        base.merge(&overlay);
        assert_eq!(
            base.allow_escape,
            Some(false),
            "None overlay should not change base"
        );
    }

    /// Verifies that allow_escape serializes correctly to JSON and TOML.
    #[test]
    fn test_allow_escape_serialization() {
        let config = SandboxConfig {
            allow_escape: Some(false),
            ..Default::default()
        };

        // JSON round-trip
        let json = serde_json::to_string(&config).unwrap();
        assert!(
            json.contains(r#""allow-escape":false"#),
            "JSON should use kebab-case: {}",
            json
        );
        let parsed: SandboxConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.allow_escape, Some(false));

        // TOML round-trip
        let toml_str = r#"allow-escape = true"#;
        let parsed: SandboxConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(parsed.allow_escape, Some(true));
    }

    /// Verifies that an embedded `[sudo]` section round-trips through JSON with
    /// kebab-case keys and is omitted when absent.
    #[test]
    fn test_sandbox_config_embeds_sudo_section() {
        use crate::sudo::SudoConfig;

        // Absent by default and omitted from serialization.
        let bare = SandboxConfig::default();
        assert!(bare.sudo.is_none());
        assert!(!bare.sudo_armed());
        let json = serde_json::to_string(&bare).unwrap();
        assert!(!json.contains("sudo"), "None sudo omitted: {json}");

        // Present and armed round-trips.
        let config = SandboxConfig {
            sudo: Some(SudoConfig {
                allow_dynamic: Some(true),
                allowed_commands: Some("apt-get *".to_string()),
                run_as: Some("root".to_string()),
                use_daemon: Some(false),
                keepalive_secs: None,
            }),
            ..Default::default()
        };
        assert!(config.sudo_armed());
        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("\"sudo\""), "sudo present: {json}");
        assert!(json.contains("\"allow-dynamic\""), "kebab-case: {json}");
        let parsed: SandboxConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, config);
    }

    /// Verifies that merging applies the overlay's `[sudo]` section field-by-field.
    #[test]
    fn test_sandbox_config_merge_sudo() {
        use crate::sudo::SudoConfig;

        let mut base = SandboxConfig {
            sudo: Some(SudoConfig {
                allowed_commands: Some("apt-get *".to_string()),
                use_daemon: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let overlay = SandboxConfig {
            sudo: Some(SudoConfig {
                allow_dynamic: Some(true),
                use_daemon: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        base.merge(&overlay);
        let sudo = base.sudo.expect("merged sudo");
        assert_eq!(sudo.allow_dynamic, Some(true)); // added
        assert_eq!(sudo.allowed_commands, Some("apt-get *".to_string())); // kept
        assert_eq!(sudo.use_daemon, Some(false)); // overridden
    }

    /// Verifies that allow_escape=None is omitted from JSON serialization.
    #[test]
    fn test_allow_escape_none_omitted_from_json() {
        let config = SandboxConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        assert!(
            !json.contains("allow-escape"),
            "None allow_escape should be omitted: {}",
            json
        );
    }
}
