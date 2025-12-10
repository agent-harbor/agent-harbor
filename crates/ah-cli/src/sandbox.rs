// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox CLI command implementation.
//!
//! This module implements the `ah agent sandbox` command, which runs processes
//! inside a sandboxed environment on Linux and macOS. Configuration is loaded
//! from the layered configuration system with the following precedence:
//!
//! CLI flags > Environment variables > CLI config file > Repo config > User config > System config
//!
//! See `specs/Public/Sandboxing/Local-Sandboxing-on-Linux.md` for the full specification.

use crate::SubcommandOverrides;
use crate::tui::FsSnapshotsType;
use ah_config_types::sandbox::{SandboxConfig, SandboxMode};
use ah_fs_snapshots::{
    FsSnapshotProvider, PreparedWorkspace, SnapshotProviderKind, WorkingCopyMode,
};
#[cfg(target_os = "macos")]
use ah_fs_snapshots_daemon::client::{DaemonClient, MacosLaunchRequest};
#[cfg(target_os = "macos")]
use ah_sandbox_macos::SbplBuilder;
use anyhow::{Context, Result};
use clap::Args;
#[cfg(target_os = "linux")]
use sandbox_core::{AgentFsOverlayConfig, ProcessConfig};
#[cfg(target_os = "macos")]
use signal_hook::{
    consts::{SIGINT, SIGQUIT, SIGTERM, SIGWINCH},
    iterator::Signals,
};
#[cfg(target_os = "macos")]
use ssz::Decode;
#[cfg(target_os = "macos")]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Filesystem provider argument for internal use
#[derive(Clone, Debug)]
enum FsProviderArg {
    /// Auto-detect the best available snapshot provider
    Auto,
    /// AgentFS overlay filesystem
    Agentfs,
    /// Git shadow commits
    Git,
    /// ZFS filesystem snapshots
    Zfs,
    /// Btrfs filesystem snapshots
    Btrfs,
    /// Disable filesystem snapshots
    Disable,
}

/// Arguments for running a command in a sandbox.
///
/// CLI flags override configuration file settings. Use environment variables
/// with the `AH_SANDBOX_*` prefix to set defaults.
///
/// # Configuration Precedence
///
/// 1. CLI flags (highest precedence)
/// 2. Environment variables (`AH_SANDBOX_*`)
/// 3. CLI config file (`--config`)
/// 4. Repo config (`.agents/config.toml`)
/// 5. User config (`~/.config/agent-harbor/config.toml`)
/// 6. System config (`/etc/agent-harbor/config.toml`)
///
/// # Example
///
/// ```sh
/// # From CLI flags
/// ah agent sandbox --allow-network yes -- curl https://example.com
///
/// # From config file (~/.config/agent-harbor/config.toml)
/// # [sandbox]
/// # allow-network = true
/// # limits.pids-max = 2048
/// ```
#[derive(Args, Clone, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct SandboxRunArgs {
    /// Sandbox type (currently only 'local' is supported)
    #[arg(long = "type", default_value = "local")]
    #[serde(skip)]
    pub sandbox_type: String,

    /// Sandbox mode: 'dynamic' (interactive read allow-list) or 'static' (RO with blacklists)
    #[arg(long, value_enum)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SandboxModeArg>,

    /// Allow internet access via slirp4netns
    #[arg(long = "allow-network", value_name = "BOOL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[allow(unused)]
    pub allow_network: Option<String>,

    /// Enable container device access (/dev/fuse, storage dirs)
    #[arg(long = "allow-containers", value_name = "BOOL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[allow(unused)]
    pub allow_containers: Option<String>,

    /// Enable KVM device access for VMs (/dev/kvm)
    #[arg(long = "allow-kvm", value_name = "BOOL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[allow(unused)]
    pub allow_kvm: Option<String>,

    /// Enable dynamic filesystem access control
    #[arg(long = "seccomp", value_name = "BOOL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[allow(unused)]
    pub seccomp: Option<String>,

    /// Enable debugging operations in sandbox (default: enabled)
    #[arg(long = "debug", value_name = "BOOL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[allow(unused)]
    pub debug: Option<String>,

    /// Policy for executable mmaps (file-map-executable)
    #[arg(long = "mmap-exec-policy", value_enum)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mmap_exec_policy: Option<MmapExecPolicyArg>,

    /// Allowlist entries for mmap when policy is deny-with-allowlist
    #[arg(long = "mmap-exec-allow", value_name = "PATH")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mmap_exec_allow: Vec<PathBuf>,

    /// Size limit for isolated /tmp tmpfs mount (e.g., "256m", "1G")
    #[arg(long = "tmpfs-size")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmpfs_size: Option<String>,

    /// Maximum PIDs allowed in sandbox (for fork-bomb protection)
    #[arg(long = "pids-max")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pids_max: Option<u32>,

    /// Maximum memory limit (e.g., "2G", "4096m")
    #[arg(long = "memory-max")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_max: Option<String>,

    /// Memory high watermark (triggers reclaim, e.g., "1G")
    #[arg(long = "memory-high")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_high: Option<String>,

    /// CPU quota and period (e.g., "80000 100000" for 80% of one core)
    #[arg(long = "cpu-max")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_max: Option<String>,

    /// Additional writable paths to bind mount
    #[arg(long = "mount-rw", value_name = "PATH")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[allow(unused)]
    pub mount_rw: Vec<PathBuf>,

    /// Paths to promote to copy-on-write overlays
    #[arg(long = "overlay", value_name = "PATH")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[allow(unused)]
    pub overlay: Vec<PathBuf>,

    /// Paths to block/hide in static mode
    #[arg(long = "blacklist", value_name = "PATH")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[allow(unused)]
    pub blacklist: Vec<PathBuf>,

    /// Path to existing AgentFS daemon socket (reuses existing daemon)
    #[arg(long = "agentfs-socket", value_name = "PATH")]
    #[serde(skip)]
    #[allow(unused)]
    pub agentfs_socket: Option<PathBuf>,

    /// Reuse an existing AgentFS branch instead of creating a new one.
    /// This allows files to persist across sandbox invocations.
    /// The branch ID can be obtained from `ah agent fs branch create`.
    #[arg(long = "branch", value_name = "BRANCH_ID")]
    #[serde(skip)]
    pub branch_id: Option<String>,

    /// Command and arguments to run in the sandbox
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    #[serde(skip)]
    pub command: Vec<String>,
}

/// Sandbox mode CLI argument
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxModeArg {
    /// Dynamic mode: interactive read allow-list with supervisor prompts
    Dynamic,
    /// Static mode: read-only with blacklists, no interactive gating
    Static,
}

/// mmap exec policy argument
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MmapExecPolicyArg {
    Allow,
    DenyWithAllowlist,
    Deny,
}

impl From<MmapExecPolicyArg> for ah_config_types::sandbox::MmapExecPolicy {
    fn from(arg: MmapExecPolicyArg) -> Self {
        match arg {
            MmapExecPolicyArg::Allow => Self::Allow,
            MmapExecPolicyArg::DenyWithAllowlist => Self::DenyWithAllowlist,
            MmapExecPolicyArg::Deny => Self::Deny,
        }
    }
}

impl From<SandboxModeArg> for SandboxMode {
    fn from(arg: SandboxModeArg) -> Self {
        match arg {
            SandboxModeArg::Dynamic => SandboxMode::Dynamic,
            SandboxModeArg::Static => SandboxMode::Static,
        }
    }
}

impl SubcommandOverrides for SandboxRunArgs {
    fn config_path(&self) -> &'static str {
        "sandbox"
    }

    fn to_config_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();

        if let Some(mode) = &self.mode {
            map.insert(
                "mode".to_string(),
                serde_json::to_value(mode).unwrap_or_default(),
            );
        }

        if let Some(allow_network) = &self.allow_network {
            if let Ok(val) = parse_bool_flag(allow_network) {
                map.insert("allow-network".to_string(), serde_json::Value::Bool(val));
            }
        }

        if let Some(allow_containers) = &self.allow_containers {
            if let Ok(val) = parse_bool_flag(allow_containers) {
                map.insert("containers".to_string(), serde_json::Value::Bool(val));
            }
        }

        if let Some(allow_kvm) = &self.allow_kvm {
            if let Ok(val) = parse_bool_flag(allow_kvm) {
                map.insert("allow-kvm".to_string(), serde_json::Value::Bool(val));
            }
        }

        if let Some(debug) = &self.debug {
            if let Ok(val) = parse_bool_flag(debug) {
                map.insert("debug".to_string(), serde_json::Value::Bool(val));
            }
        }

        if let Some(policy) = &self.mmap_exec_policy {
            map.insert(
                "mmap-exec-policy".to_string(),
                serde_json::to_value(policy).unwrap_or_default(),
            );
        }

        if !self.mmap_exec_allow.is_empty() {
            let paths: Vec<String> =
                self.mmap_exec_allow.iter().map(|p| p.to_string_lossy().to_string()).collect();
            map.insert(
                "mmap-exec-allowlist".to_string(),
                serde_json::Value::Array(
                    paths.into_iter().map(serde_json::Value::String).collect(),
                ),
            );
        }

        if let Some(tmpfs_size) = &self.tmpfs_size {
            map.insert(
                "tmpfs-size".to_string(),
                serde_json::Value::String(tmpfs_size.clone()),
            );
        }

        if !self.mount_rw.is_empty() {
            let paths: Vec<String> =
                self.mount_rw.iter().map(|p| p.to_string_lossy().to_string()).collect();
            map.insert("rw-paths".to_string(), serde_json::to_value(paths).unwrap());
        }

        if !self.overlay.is_empty() {
            let paths: Vec<String> =
                self.overlay.iter().map(|p| p.to_string_lossy().to_string()).collect();
            map.insert(
                "overlay-paths".to_string(),
                serde_json::to_value(paths).unwrap(),
            );
        }

        if !self.blacklist.is_empty() {
            let paths: Vec<String> =
                self.blacklist.iter().map(|p| p.to_string_lossy().to_string()).collect();
            map.insert(
                "blacklist-paths".to_string(),
                serde_json::to_value(paths).unwrap(),
            );
        }

        // Handle limits as a nested structure
        let mut limits = serde_json::Map::new();
        if let Some(pids_max) = self.pids_max {
            limits.insert(
                "pids-max".to_string(),
                serde_json::Value::Number(pids_max.into()),
            );
        }
        if let Some(memory_max) = &self.memory_max {
            limits.insert(
                "memory-max".to_string(),
                serde_json::Value::String(memory_max.clone()),
            );
        }
        if let Some(memory_high) = &self.memory_high {
            limits.insert(
                "memory-high".to_string(),
                serde_json::Value::String(memory_high.clone()),
            );
        }
        if let Some(cpu_max) = &self.cpu_max {
            limits.insert(
                "cpu-max".to_string(),
                serde_json::Value::String(cpu_max.clone()),
            );
        }
        if !limits.is_empty() {
            map.insert("limits".to_string(), serde_json::Value::Object(limits));
        }

        serde_json::Value::Object(map)
    }
}

impl SandboxRunArgs {
    /// Build effective configuration by merging CLI args over config file settings.
    ///
    /// CLI arguments take precedence over config file values. Default values are
    /// applied last for any unspecified options.
    fn build_effective_config(&self, config: Option<&SandboxConfig>) -> SandboxConfig {
        use ah_config_types::sandbox::SandboxLimits;

        // Start with config file values or defaults
        let mut effective = config.cloned().unwrap_or_default();

        // Override with CLI arguments (only if explicitly provided)
        if let Some(mode) = self.mode {
            effective.mode = Some(mode.into());
        }

        if let Some(ref allow_network) = self.allow_network {
            if let Ok(val) = parse_bool_flag(allow_network) {
                effective.allow_network = Some(val);
            }
        }

        if let Some(ref allow_containers) = self.allow_containers {
            if let Ok(val) = parse_bool_flag(allow_containers) {
                effective.containers = Some(val);
            }
        }

        if let Some(ref allow_kvm) = self.allow_kvm {
            if let Ok(val) = parse_bool_flag(allow_kvm) {
                effective.allow_kvm = Some(val);
            }
        }

        if let Some(ref debug) = self.debug {
            if let Ok(val) = parse_bool_flag(debug) {
                effective.debug = Some(val);
            }
        }

        if let Some(policy) = self.mmap_exec_policy {
            effective.mmap_exec_policy = Some(policy.into());
        }

        if !self.mmap_exec_allow.is_empty() {
            effective.mmap_exec_allowlist =
                self.mmap_exec_allow.iter().map(|p| p.to_string_lossy().to_string()).collect();
        }

        if let Some(ref tmpfs_size) = self.tmpfs_size {
            effective.tmpfs_size = Some(tmpfs_size.clone());
        }

        // Merge path lists (CLI paths append/replace config paths)
        if !self.mount_rw.is_empty() {
            effective.rw_paths =
                self.mount_rw.iter().map(|p| p.to_string_lossy().to_string()).collect();
        }

        if !self.overlay.is_empty() {
            effective.overlay_paths =
                self.overlay.iter().map(|p| p.to_string_lossy().to_string()).collect();
        }

        if !self.blacklist.is_empty() {
            effective.blacklist_paths =
                self.blacklist.iter().map(|p| p.to_string_lossy().to_string()).collect();
        }

        // Merge limits
        let mut limits = effective.limits.clone().unwrap_or_default();
        if let Some(pids_max) = self.pids_max {
            limits.pids_max = Some(pids_max);
        }
        if let Some(ref memory_max) = self.memory_max {
            limits.memory_max = Some(memory_max.clone());
        }
        if let Some(ref memory_high) = self.memory_high {
            limits.memory_high = Some(memory_high.clone());
        }
        if let Some(ref cpu_max) = self.cpu_max {
            limits.cpu_max = Some(cpu_max.clone());
        }

        // Only set limits if any were specified
        if limits != SandboxLimits::default()
            || self.pids_max.is_some()
            || self.memory_max.is_some()
            || self.memory_high.is_some()
            || self.cpu_max.is_some()
        {
            effective.limits = Some(limits);
        }

        effective
    }

    /// Execute the sandbox run command with merged configuration.
    ///
    /// Configuration is merged with precedence: CLI flags > config file > defaults
    pub async fn run(
        self,
        fs_snapshots: Option<FsSnapshotsType>,
        config: Option<&SandboxConfig>,
    ) -> Result<()> {
        let fs_snapshots = fs_snapshots.unwrap_or(FsSnapshotsType::Auto);

        // Build effective configuration by merging CLI args with config file settings
        let effective_config = self.build_effective_config(config);

        // Validate the effective configuration
        effective_config.validate().map_err(|e| anyhow::anyhow!("{}", e))?;

        let SandboxRunArgs {
            sandbox_type,
            agentfs_socket,
            branch_id,
            command,
            ..
        } = self;

        if sandbox_type != "local" {
            return Err(anyhow::anyhow!(
                "Only 'local' sandbox type is currently supported"
            ));
        }

        // Extract effective values from merged configuration
        let allow_network = effective_config.effective_allow_network();
        #[allow(unused_variables)]
        let allow_containers = effective_config.effective_containers();
        #[allow(unused_variables)]
        let allow_kvm = effective_config.effective_allow_kvm();
        #[allow(unused_variables)]
        let debug_enabled = effective_config.effective_debug();
        #[allow(unused_variables)]
        let seccomp = effective_config.mode == Some(SandboxMode::Dynamic);
        #[allow(unused_variables)]
        let mount_rw: Vec<PathBuf> = effective_config.rw_paths.iter().map(PathBuf::from).collect();
        #[allow(unused_variables)]
        let overlay: Vec<PathBuf> =
            effective_config.overlay_paths.iter().map(PathBuf::from).collect();
        #[allow(unused_variables)]
        let tmpfs_size = effective_config.effective_tmpfs_size().to_string();
        #[allow(unused_variables)]
        let mmap_exec_policy = effective_config.effective_mmap_exec_policy();
        #[allow(unused_variables)]
        let mmap_exec_allowlist = effective_config.effective_mmap_exec_allowlist();

        #[cfg(target_os = "macos")]
        let mmap_exec_policy_launcher: ah_macos_launcher::MmapExecPolicy = match mmap_exec_policy {
            ah_config_types::sandbox::MmapExecPolicy::Allow => {
                ah_macos_launcher::MmapExecPolicy::Allow
            }
            ah_config_types::sandbox::MmapExecPolicy::DenyWithAllowlist => {
                ah_macos_launcher::MmapExecPolicy::DenyWithAllowlist
            }
            ah_config_types::sandbox::MmapExecPolicy::Deny => {
                ah_macos_launcher::MmapExecPolicy::Deny
            }
        };

        // Log effective configuration
        tracing::info!(
            mode = ?effective_config.effective_mode(),
            debug_enabled = debug_enabled,
            allow_network = allow_network,
            allow_containers = allow_containers,
            allow_kvm = allow_kvm,
            tmpfs_size = %tmpfs_size,
            mmap_exec_policy = ?mmap_exec_policy,
            "Sandbox effective configuration"
        );

        // On non-Linux targets, these variables are unused; mark them as used to silence warnings
        #[cfg(not(target_os = "linux"))]
        let _ = (
            &allow_network,
            &allow_containers,
            &allow_kvm,
            &seccomp,
            &debug_enabled,
            &mount_rw,
            &overlay,
            &tmpfs_size,
            &mmap_exec_policy,
            &mmap_exec_allowlist,
        );

        if command.is_empty() {
            return Err(anyhow::anyhow!("No command specified to run in sandbox"));
        }

        let workspace_path =
            std::env::current_dir().context("Failed to get current working directory")?;

        let prepared_workspace = prepare_workspace_with_fallback(
            &workspace_path,
            fs_snapshots.clone(),
            agentfs_socket.as_deref(),
            branch_id.as_deref(),
        )
        .await
        .context("Failed to prepare writable workspace with any provider")?;

        // Log telemetry about provider selection
        tracing::info!(
            provider = ?prepared_workspace.provider,
            working_copy = ?prepared_workspace.working_copy,
            path = %prepared_workspace.exec_path.display(),
            "Prepared sandbox workspace telemetry"
        );

        // Additional structured logging for monitoring
        tracing::debug!(
            provider_kind = ?prepared_workspace.provider,
            workspace_mode = ?prepared_workspace.working_copy,
            exec_path = %prepared_workspace.exec_path.display(),
            cleanup_token = %prepared_workspace.cleanup_token,
            "Workspace preparation details"
        );

        tracing::info!(
            workspace_path = %prepared_workspace.exec_path.display(),
            working_copy = ?prepared_workspace.working_copy,
            provider = ?prepared_workspace.provider,
            fs_snapshots = ?fs_snapshots,
            "Prepared sandbox workspace"
        );

        if prepared_workspace.provider == SnapshotProviderKind::Disable {
            tracing::warn!("No filesystem snapshot provider available; using in-place workspace");
        }

        let cleanup_token = prepared_workspace.cleanup_token.clone();
        let provider_kind = prepared_workspace.provider;
        #[allow(unused)]
        let mut env_vars: Vec<(String, String)> = std::env::vars().collect();
        #[allow(unused_mut)]
        let mut command = command;

        #[cfg(target_os = "linux")]
        let result: Result<()> = {
            let exec_dir = prepared_workspace.exec_path.clone();

            // F18: Bind-mount approach for AgentFS isolation.
            // When using AgentFS, the FUSE mount (exec_dir) is bind-mounted to the
            // original working directory (workspace_path) inside the sandbox's private
            // mount namespace. This provides the same isolation guarantees as ZFS/Btrfs/Git.
            //
            // The key insight: if workspace_path != exec_dir, the working directory is
            // outside the FUSE mount, and we need to bind-mount the overlay view.
            let (sandbox_working_dir, agentfs_overlay_config) =
                if provider_kind == SnapshotProviderKind::AgentFs && workspace_path != exec_dir {
                    tracing::info!(
                        target: "ah::sandbox::agentfs",
                        fuse_mount = %exec_dir.display(),
                        working_dir = %workspace_path.display(),
                        "Configuring AgentFS bind-mount: {} -> {}",
                        exec_dir.display(),
                        workspace_path.display()
                    );

                    // Find the FUSE mount root by looking for .agentfs/control
                    let fuse_mount_root =
                        find_agentfs_mount_root(&exec_dir).unwrap_or_else(|| exec_dir.clone());

                    let config = Some(AgentFsOverlayConfig {
                        fuse_mount_path: fuse_mount_root.to_string_lossy().to_string(),
                        branch_view_path: exec_dir.to_string_lossy().to_string(),
                        branch_id: None, // Could extract from cleanup_token if needed
                    });

                    // Use original workspace path as working directory
                    (workspace_path.clone(), config)
                } else {
                    // Either not AgentFS, or workspace is already inside the FUSE mount
                    // (no bind mount needed - access the FUSE mount directly)
                    (exec_dir.clone(), None)
                };

            tracing::info!(
                workspace_path = %sandbox_working_dir.display(),
                command = ?command,
                allow_network = allow_network,
                allow_containers = allow_containers,
                allow_kvm = allow_kvm,
                seccomp = seccomp,
                debug_enabled = debug_enabled,
                mount_rw = ?mount_rw,
                overlay = ?overlay,
                agentfs_bind_mount = agentfs_overlay_config.is_some(),
                "Running command inside sandbox workspace"
            );

            // Use the new SandboxArgs struct instead of deprecated function
            let mut sandbox = create_sandbox(SandboxArgs {
                allow_network,
                allow_containers,
                allow_kvm,
                seccomp,
                seccomp_debug: debug_enabled,
                mount_rw: &mount_rw,
                overlay: &overlay,
                working_dir: Some(sandbox_working_dir.as_path()),
                tmpfs_size: Some(&tmpfs_size),
            })?
            .with_process_config(ProcessConfig {
                command,
                working_dir: Some(sandbox_working_dir.to_string_lossy().to_string()),
                env: env_vars,
                tmpfs_size: Some(tmpfs_size.clone()),
                // Network isolation is enabled by default (net_ns = true)
                // When allow_network is true, slirp4netns provides internet access
                net_isolation: true,           // Always isolate for security
                allow_internet: allow_network, // Internet access via slirp4netns if requested
                // F18: Configure AgentFS overlay bind-mount for filesystem isolation
                agentfs_overlay: agentfs_overlay_config,
            });

            let exec_result = sandbox.exec_process().await;

            if let Err(err) = sandbox.stop() {
                tracing::warn!(error = %err, "Sandbox stop cleanup encountered an error");
            }

            if let Err(err) = sandbox.cleanup().await {
                tracing::warn!(error = %err, "Sandbox filesystem cleanup encountered an error");
            }

            let outcome =
                exec_result.context("Failed to execute command inside sandbox").map(|_| {
                    tracing::info!("Sandbox command completed successfully");
                });

            cleanup_prepared_workspace(&workspace_path, provider_kind, &cleanup_token);

            outcome
        };

        #[cfg(target_os = "macos")]
        let result: Result<()> = {
            use ah_macos_launcher::launch_in_sandbox;

            let exec_dir = prepared_workspace.exec_path.clone();
            let mut launcher_mounts = mount_rw.to_vec();
            let tools_dir = discover_sandbox_tools_dir();
            let original_path = std::env::var("PATH").unwrap_or_default();
            command =
                rewrite_command_with_sandbox_tools(command, tools_dir.as_deref(), &original_path);
            // Prefer running commands from the prepared workspace. This path is
            // also used as the default workdir when no chroot is requested.
            let mut chroot_workdir: Option<PathBuf> = Some(exec_dir.clone());
            // The daemon (running as root) can chroot even when the CLI is
            // unprivileged. Track a daemon chroot separately from the local
            // launcher so fallback execution can still succeed without chroot.
            let mut daemon_chroot_root: Option<PathBuf> = None;
            let mut launcher_chroot_root: Option<PathBuf> = None;
            let mut extra_rw: Vec<PathBuf> = Vec::new();
            let mut unix_socket_allow: Vec<PathBuf> = Vec::new();
            let socket_parent = std::env::var("AGENTFS_INTERPOSE_SOCKET")
                .ok()
                .and_then(|p| PathBuf::from(p).parent().map(PathBuf::from));
            if let Some(dir) = tools_dir.as_ref() {
                let bin = dir.join("bin");
                if let Some(bin_str) = bin.to_str() {
                    // Prepend tools bin to PATH for the sandboxed process
                    let new_path = if original_path.is_empty() {
                        bin_str.to_string()
                    } else {
                        format!("{}:{}", bin_str, original_path)
                    };
                    std::env::set_var("PATH", &new_path);
                    // Ensure exec is allowed for tools dir
                    launcher_mounts.push(bin.clone());
                }
                // Export for child processes to discover
                std::env::set_var("AH_SANDBOX_TOOLS_DIR", dir);

                // Prepare a chroot that keeps the AgentFS runtime and socket reachable while
                // ensuring SIP-safe binaries are used from process start.
                //
                // Use a dedicated temp directory for chroot artifacts to avoid polluting
                // the workspace (especially important when running from source tree).
                let chroot_staging_dir = std::env::var("AH_SANDBOX_CHROOT_STAGING")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| std::env::temp_dir().join("ah-sandbox-chroot"));

                let mut candidate_root = exec_dir.clone();
                if let Some(parent) = socket_parent.as_ref() {
                    candidate_root = common_prefix_path(&candidate_root, parent);
                }

                if candidate_root != Path::new("/") {
                    // Create chroot structure in staging directory instead of polluting workspace
                    let staging_root =
                        chroot_staging_dir.join(format!("sandbox-{}", std::process::id()));
                    let _ = std::fs::create_dir_all(&staging_root);

                    // 1) symlink ./bin -> <tools>/bin if missing
                    let branch_bin = staging_root.join("bin");
                    if !branch_bin.exists() {
                        let _ = symlink(&bin, &branch_bin);
                    }
                    let branch_usr = staging_root.join("usr");
                    let branch_usr_bin = branch_usr.join("bin");
                    if !branch_usr_bin.exists() {
                        std::fs::create_dir_all(&branch_usr).ok();
                        let _ = symlink("../bin", &branch_usr_bin);
                    }

                    // 2) mirror the absolute path of exec_dir inside the chroot so absolute host paths resolve.
                    if let Ok(abs_exec) = exec_dir.canonicalize() {
                        if let Err(err) = mirror_absolute_path(&staging_root, &abs_exec) {
                            tracing::warn!(error = %err, "Failed to mirror absolute exec path inside chroot");
                        }
                    }

                    // 3) mirror the original candidate_root (workspace) inside staging
                    if let Ok(abs_workspace) = candidate_root.canonicalize() {
                        if let Err(err) = mirror_absolute_path(&staging_root, &abs_workspace) {
                            tracing::warn!(error = %err, "Failed to mirror workspace path inside chroot staging");
                        }
                    }

                    // Provide /tmp within the chroot to keep common tools working.
                    let _ = std::fs::create_dir_all(staging_root.join("tmp"));
                    let branch_private_tmp = staging_root.join("private").join("tmp");
                    if !branch_private_tmp.exists() {
                        if let Some(parent) = branch_private_tmp.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let _ = symlink("../tmp", &branch_private_tmp);
                    }

                    // Use staging_root as chroot, with workdir pointing to exec_dir's mirrored location
                    chroot_workdir = exec_dir
                        .canonicalize()
                        .ok()
                        .map(|abs| Path::new("/").join(abs.strip_prefix("/").unwrap_or(&abs)));
                    daemon_chroot_root = Some(staging_root.clone());

                    tracing::debug!(
                        staging_root = %staging_root.display(),
                        chroot_workdir = ?chroot_workdir,
                        "Using chroot staging directory"
                    );

                    if unsafe { libc::geteuid() } == 0 {
                        launcher_chroot_root = daemon_chroot_root.clone();
                    } else {
                        tracing::info!(
                            "Skipping local chroot: process not running as root; daemon will chroot on our behalf"
                        );
                    }
                }
            }

            let chroot_env_value = daemon_chroot_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "disabled".to_string());
            env_vars.retain(|(k, _)| k != "AH_SANDBOX_CHROOT_ROOT");
            env_vars.push(("AH_SANDBOX_CHROOT_ROOT".into(), chroot_env_value.clone()));
            std::env::set_var("AH_SANDBOX_CHROOT_ROOT", &chroot_env_value);

            // Ensure AgentFS interpose env vars point to a path reachable from potential chroots.
            // Use the workspace-local .agentfs-runtime by default, and keep a symlink to the
            // actual daemon socket if it already exists elsewhere.
            let hinted_runtime = workspace_path.join(".agentfs-runtime");
            let _ = std::fs::create_dir_all(&hinted_runtime);
            let hinted_socket = hinted_runtime.join("agentfs.sock");
            if let Ok(existing_sock) = std::env::var("AGENTFS_INTERPOSE_SOCKET") {
                let existing_path = PathBuf::from(existing_sock);
                if existing_path != hinted_socket {
                    let _ = std::fs::remove_file(&hinted_socket);
                    let _ = std::os::unix::fs::symlink(&existing_path, &hinted_socket);
                }
            }
            tracing::info!(
                hinted_runtime = %hinted_runtime.display(),
                hinted_socket = %hinted_socket.display(),
                "Prepared workspace-local AgentFS runtime hint"
            );

            // Allow shim to talk to interpose socket/runtime
            let mut record_socket_path = |socket: &Path| {
                if let Some(parent) = socket.parent() {
                    extra_rw.push(parent.to_path_buf());
                }
                extra_rw.push(socket.to_path_buf());
                unix_socket_allow.push(socket.to_path_buf());

                // Seatbelt resolves symlinks, so also allow the canonical target to
                // avoid AF_UNIX connect denials when we point a workspace-local
                // stub at the real daemon socket.
                if let Ok(target) = socket.read_link().or_else(|_| socket.canonicalize()) {
                    if target != *socket {
                        if let Some(parent) = target.parent() {
                            extra_rw.push(parent.to_path_buf());
                        }
                        extra_rw.push(target.clone());
                        unix_socket_allow.push(target);
                    }
                }
            };

            if let Ok(socket_path) = std::env::var("AGENTFS_INTERPOSE_SOCKET") {
                record_socket_path(&PathBuf::from(socket_path));
            }
            if let Ok(runtime_dir) = std::env::var("AGENTFS_INTERPOSE_RUNTIME_DIR") {
                extra_rw.push(PathBuf::from(runtime_dir));
            }

            // Sync env_vars with any late-bound AgentFS variables so the child sees them.
            for key in [
                "AGENTFS_INTERPOSE_SOCKET",
                "AGENTFS_INTERPOSE_RUNTIME_DIR",
                "AGENTFS_BRANCH_ID",
            ] {
                if let Ok(val) = std::env::var(key) {
                    env_vars.retain(|(k, _)| k != key);
                    env_vars.push((key.to_string(), val));
                }
            }

            // Final guard: ensure interpose envs are present even if earlier steps were skipped.
            if std::env::var("AGENTFS_INTERPOSE_SOCKET").is_err() {
                std::env::set_var("AGENTFS_INTERPOSE_SOCKET", &hinted_socket);
            }
            if std::env::var("AGENTFS_INTERPOSE_RUNTIME_DIR").is_err() {
                std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", &hinted_runtime);
            }
            env_vars.retain(|(k, _)| k != "AGENTFS_INTERPOSE_SOCKET");
            env_vars.push((
                "AGENTFS_INTERPOSE_SOCKET".into(),
                hinted_socket.to_string_lossy().into_owned(),
            ));
            env_vars.retain(|(k, _)| k != "AGENTFS_INTERPOSE_RUNTIME_DIR");
            env_vars.push((
                "AGENTFS_INTERPOSE_RUNTIME_DIR".into(),
                hinted_runtime.to_string_lossy().into_owned(),
            ));
            if let Ok(sock) = std::env::var("AGENTFS_INTERPOSE_SOCKET") {
                unix_socket_allow.push(PathBuf::from(sock));
            }

            // Default daemon control socket for macOS interpose if not provided.
            if std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET").is_err() {
                if let Ok(home) = std::env::var("HOME") {
                    let default_socket = PathBuf::from(home)
                        .join("Library/Caches/agent-harbor/run/agentfsd/ah-fs-snapshots-daemon");
                    std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &default_socket);
                    env_vars.push((
                        "AH_FS_SNAPSHOTS_DAEMON_SOCKET".into(),
                        default_socket.to_string_lossy().into_owned(),
                    ));
                }
            }

            // For AgentFS interpose, ensure the shim is injected so file I/O
            // is redirected to the AgentFS daemon branch. The harness already
            // sets AGENTFS_INTERPOSE_SOCKET and AGENTFS_BRANCH_ID; we add the
            // dylib injection here.
            if provider_kind == SnapshotProviderKind::AgentFs {
                if let Some(shim_path) = find_agentfs_interpose_shim() {
                    let shim = shim_path.to_string_lossy().into_owned();
                    env_vars.retain(|(k, _)| k != "DYLD_INSERT_LIBRARIES");
                    env_vars.push(("DYLD_INSERT_LIBRARIES".into(), shim));
                    std::env::set_var("DYLD_INSERT_LIBRARIES", shim_path);
                } else {
                    tracing::warn!(
                        "AgentFS interpose shim not found; DYLD_INSERT_LIBRARIES not set"
                    );
                }
                env_vars.push(("AGENTFS_INTERPOSE_ENABLED".into(), "1".into()));
                std::env::set_var("AGENTFS_INTERPOSE_ENABLED", "1");
            }

            tracing::info!(
                agentfs_socket_env = ?std::env::var("AGENTFS_INTERPOSE_SOCKET"),
                agentfs_runtime_env = ?std::env::var("AGENTFS_INTERPOSE_RUNTIME_DIR"),
                agentfs_branch_env = ?std::env::var("AGENTFS_BRANCH_ID"),
                dyld_env = ?std::env::var("DYLD_INSERT_LIBRARIES"),
                "mac sandbox env before launch"
            );

            tracing::info!(
                workspace_path = %exec_dir.display(),
                command = ?command,
                allow_network = allow_network,
                "Running command inside macOS sandbox workspace"
            );

            let command_for_daemon = command.clone();
            let daemon_chroot_root_clone = daemon_chroot_root.clone();

            let launcher_config = configure_macos_launcher(
                command,
                allow_network,
                chroot_workdir.as_deref(),
                daemon_chroot_root.as_deref(),
                &launcher_mounts,
                mmap_exec_policy_launcher,
                &mmap_exec_allowlist,
                &extra_rw,
                &unix_socket_allow,
            );

            let mut launcher_config = launcher_config;
            if let Some(dir) = tools_dir {
                if let Some(bin_str) = dir.join("bin").to_str() {
                    launcher_config = launcher_config.allow_exec(bin_str);
                }
                if let Some(root) = daemon_chroot_root.as_ref() {
                    launcher_config = launcher_config.root(root.to_string_lossy().to_string());
                }
            }

            // Fallback configuration must not attempt a chroot when the CLI is
            // unprivileged; otherwise the local launcher will fail after daemon
            // fallback. Keep the daemon configuration (with chroot) intact.
            let mut fallback_launcher_config = launcher_config.clone();
            if launcher_chroot_root.is_none() {
                fallback_launcher_config.root = None;
                fallback_launcher_config.workdir = Some(exec_dir.to_string_lossy().into_owned());
            }

            // Prefer daemon-launched trampoline (root) when available; fall back to in-process launcher.
            // The macOS daemon can occasionally misbehave (e.g., stale EAGAIN on non-blocking sockets)
            // causing the request to hang. Guard the daemon path with a short timeout so tests remain
            // responsive and we still exercise the local launcher when the daemon is unhealthy.
            let daemon_result = {
                use std::sync::mpsc;
                use std::time::Duration;

                let session_server = SessionServer::start()?;
                let session_socket_path = session_server.socket_path.clone();
                let request = build_macos_launch_request(
                    &command_for_daemon,
                    &env_vars,
                    chroot_workdir.as_deref(),
                    daemon_chroot_root_clone.as_deref(),
                    &launcher_config,
                    Some(&session_socket_path),
                );

                request.and_then(|req| {
                    let (tx, rx) = mpsc::channel();
                    std::thread::spawn(move || {
                        let res = launch_via_daemon(req, session_server)
                            .map_err(|err| anyhow::anyhow!(format!("daemon launch failed: {err}")));
                        let _ = tx.send(res);
                    });

                    rx.recv_timeout(Duration::from_secs(5))
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("daemon launch timed out")))
                })
            };

            let result = match daemon_result {
                Ok(()) => Ok(()),
                Err(err) => {
                    tracing::warn!(error = %err, "Daemon launch unavailable; falling back to local launcher");
                    launch_in_sandbox(fallback_launcher_config)
                }
            };

            cleanup_prepared_workspace(&workspace_path, provider_kind, &cleanup_token);
            result
        };

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result: Result<()> = {
            cleanup_prepared_workspace(&workspace_path, provider_kind, &cleanup_token);
            Err(anyhow::anyhow!(
                "Sandbox functionality is only available on Linux and macOS"
            ))
        };

        result
    }
}

/// Convert FsSnapshotsType to internal FsProviderArg
fn convert_fs_snapshots_type(fs_snapshots: FsSnapshotsType) -> FsProviderArg {
    match fs_snapshots {
        FsSnapshotsType::Auto => FsProviderArg::Auto,
        FsSnapshotsType::Agentfs => FsProviderArg::Agentfs,
        FsSnapshotsType::Git => FsProviderArg::Git,
        FsSnapshotsType::Zfs => FsProviderArg::Zfs,
        FsSnapshotsType::Btrfs => FsProviderArg::Btrfs,
        FsSnapshotsType::Disable => FsProviderArg::Disable,
    }
}

/// Prepare a writable workspace using FS snapshots with fallback logic
///
/// # Arguments
/// * `workspace_path` - The path to the workspace directory
/// * `fs_snapshots` - The filesystem snapshot provider type to use
/// * `agentfs_socket` - Optional path to an existing AgentFS daemon socket
/// * `branch_id` - Optional branch ID to reuse instead of creating a new branch
pub async fn prepare_workspace_with_fallback(
    workspace_path: &std::path::Path,
    fs_snapshots: FsSnapshotsType,
    agentfs_socket: Option<&std::path::Path>,
    branch_id: Option<&str>,
) -> Result<PreparedWorkspace> {
    #[cfg(not(feature = "agentfs"))]
    let _ = (agentfs_socket, branch_id);

    let fs_provider = convert_fs_snapshots_type(fs_snapshots);
    // Handle explicit provider selection or auto-detection
    match fs_provider {
        FsProviderArg::Disable => {
            tracing::info!("Filesystem snapshots disabled by user request");
            return Ok(PreparedWorkspace {
                exec_path: workspace_path.to_path_buf(),
                working_copy: WorkingCopyMode::InPlace,
                provider: SnapshotProviderKind::Disable,
                cleanup_token: ah_fs_snapshots::generate_unique_id(),
            });
        }
        FsProviderArg::Agentfs => {
            #[cfg(feature = "agentfs")]
            {
                // F16: Enhanced telemetry for AgentFS provider selection
                tracing::info!(
                    target: "ah::sandbox::agentfs",
                    provider_requested = "agentfs",
                    workspace_path = %workspace_path.display(),
                    platform = std::env::consts::OS,
                    "AgentFS provider explicitly requested for sandbox"
                );

                let provider = ah_fs_snapshots::AgentFsProvider::new();

                // Hint the interpose daemon to place its runtime/socket inside the prepared
                // workspace so a future chroot can still reach the socket path. This also keeps
                // socket paths stable for tests that want to assert location.
                #[cfg(target_os = "macos")]
                {
                    use std::fs;
                    let hinted_runtime = workspace_path.join(".agentfs-runtime");
                    if let Err(err) = fs::create_dir_all(&hinted_runtime) {
                        tracing::warn!(
                            error = %err,
                            path = %hinted_runtime.display(),
                            "Failed to create hinted AgentFS runtime directory"
                        );
                    } else {
                        let hinted_socket = hinted_runtime.join("agentfs.sock");
                        // If a daemon is already running at a different socket path, add a
                        // symlink so the hinted path resolves inside potential chroots.
                        if let Ok(existing_sock) = std::env::var("AGENTFS_INTERPOSE_SOCKET") {
                            let existing_path = PathBuf::from(existing_sock);
                            if hinted_socket != existing_path {
                                if let Some(parent) = hinted_socket.parent() {
                                    let _ = fs::create_dir_all(parent);
                                }
                                let _ = std::fs::remove_file(&hinted_socket);
                                if let Err(err) =
                                    std::os::unix::fs::symlink(&existing_path, &hinted_socket)
                                {
                                    tracing::warn!(
                                        error = %err,
                                        from = %existing_path.display(),
                                        to = %hinted_socket.display(),
                                        "Failed to create socket symlink for chroot visibility"
                                    );
                                }
                            }
                        }

                        std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", &hinted_runtime);
                        std::env::set_var("AGENTFS_INTERPOSE_SOCKET", &hinted_socket);
                        tracing::info!(
                            runtime_dir = %hinted_runtime.display(),
                            socket = %hinted_socket.display(),
                            "Hinting AgentFS interpose daemon to use workspace-local runtime"
                        );
                    }
                }

                if let Some(socket_path) = agentfs_socket {
                    let effective_socket: PathBuf = socket_path.to_path_buf();

                    // Export the supplied socket so downstream steps (hints, shim) see it.
                    std::env::set_var("AGENTFS_INTERPOSE_SOCKET", &effective_socket);
                    if let Some(parent) = effective_socket.parent() {
                        std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", parent);
                    }

                    // Use existing daemon socket
                    tracing::info!(
                        target: "ah::sandbox::agentfs",
                        socket = %effective_socket.display(),
                        transport = if cfg!(target_os = "linux") { "fuse" } else { "interpose" },
                        "Connecting to existing AgentFS daemon"
                    );
                    let mode = WorkingCopyMode::CowOverlay; // Default for socket reuse
                    match provider.prepare_writable_workspace_with_socket(
                        workspace_path,
                        mode,
                        &effective_socket,
                    ) {
                        Ok(workspace) => {
                            // Propagate the actual socket/runtime into the parent env so the
                            // shim sees it even if the original env lacked these vars.
                            if effective_socket != socket_path {
                                std::env::set_var("AGENTFS_INTERPOSE_SOCKET", &effective_socket);
                            }
                            if let Some(parent) = effective_socket.parent() {
                                std::env::set_var("AGENTFS_INTERPOSE_RUNTIME_DIR", parent);
                            }
                            tracing::info!(
                                target: "ah::sandbox::agentfs",
                                provider = "AgentFS",
                                mode = ?mode,
                                agentfs_socket = %socket_path.display(),
                                exec_path = %workspace.exec_path.display(),
                                cleanup_token = %workspace.cleanup_token,
                                transport = if cfg!(target_os = "linux") { "fuse" } else { "interpose" },
                                "Successfully prepared AgentFS workspace with existing daemon"
                            );
                            return Ok(workspace);
                        }
                        Err(e) => {
                            tracing::warn!(
                                target: "ah::sandbox::agentfs",
                                socket = %socket_path.display(),
                                error = %e,
                                "Failed to prepare AgentFS workspace with existing daemon"
                            );
                        }
                    }
                } else {
                    // Auto-discover daemon or start new one
                    tracing::debug!(
                        target: "ah::sandbox::agentfs",
                        "Detecting AgentFS capabilities for workspace"
                    );
                    let capabilities = provider.detect_capabilities(workspace_path);

                    tracing::info!(
                        target: "ah::sandbox::agentfs",
                        capability_score = capabilities.score,
                        supports_cow_overlay = capabilities.supports_cow_overlay,
                        notes = ?capabilities.notes,
                        "AgentFS capability detection completed"
                    );

                    if capabilities.score > 0 {
                        let modes_to_try = if capabilities.supports_cow_overlay {
                            vec![WorkingCopyMode::CowOverlay]
                        } else {
                            vec![WorkingCopyMode::InPlace]
                        };

                        for mode in modes_to_try {
                            tracing::debug!(
                                target: "ah::sandbox::agentfs",
                                mode = ?mode,
                                branch_id = ?branch_id,
                                "Trying AgentFS workspace preparation mode"
                            );

                            // Use branch reuse if a branch_id was provided
                            let result = if let Some(existing_branch) = branch_id {
                                tracing::info!(
                                    target: "ah::sandbox::agentfs",
                                    branch_id = %existing_branch,
                                    "Reusing existing AgentFS branch for persistence"
                                );
                                provider.prepare_writable_workspace_with_branch(
                                    workspace_path,
                                    mode,
                                    existing_branch,
                                )
                            } else {
                                provider.prepare_writable_workspace(workspace_path, mode)
                            };

                            match result {
                                Ok(workspace) => {
                                    tracing::info!(
                                        target: "ah::sandbox::agentfs",
                                        provider = "AgentFS",
                                        mode = ?mode,
                                        exec_path = %workspace.exec_path.display(),
                                        cleanup_token = %workspace.cleanup_token,
                                        transport = if cfg!(target_os = "linux") { "fuse" } else { "interpose" },
                                        branch_reused = branch_id.is_some(),
                                        "Successfully prepared AgentFS sandbox workspace"
                                    );
                                    return Ok(workspace);
                                }
                                Err(err) => {
                                    tracing::debug!(
                                        target: "ah::sandbox::agentfs",
                                        mode = ?mode,
                                        error = %err,
                                        "AgentFS provider failed in this mode"
                                    );
                                    continue;
                                }
                            }
                        }
                    }
                }
                return Err(anyhow::anyhow!(
                    "AgentFS provider explicitly requested but not available or failed to initialize. \
                     Troubleshooting hints: \
                     1. Ensure daemon is running: just start-ah-fs-snapshots-daemon \
                     2. Check mount: ls /tmp/agentfs/.agentfs/control \
                     3. View daemon logs: just check-ah-fs-snapshots-daemon"
                ));
            }
            #[cfg(not(feature = "agentfs"))]
            {
                return Err(anyhow::anyhow!(
                    "AgentFS provider requested but not compiled (missing 'agentfs' feature)"
                ));
            }
        }
        FsProviderArg::Zfs => {
            #[cfg(feature = "zfs")]
            {
                tracing::info!("Trying ZFS provider (explicitly requested)");
                let provider = ah_fs_snapshots::ZfsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let modes_to_try = if capabilities.supports_cow_overlay {
                        vec![WorkingCopyMode::CowOverlay]
                    } else {
                        vec![WorkingCopyMode::InPlace]
                    };

                    for mode in modes_to_try {
                        tracing::debug!(
                            mode = ?mode,
                            branch_id = ?branch_id,
                            "Trying ZFS workspace preparation mode"
                        );

                        // Use branch reuse if a branch_id was provided
                        let result = if let Some(existing_branch) = branch_id {
                            tracing::info!(
                                branch_id = %existing_branch,
                                "Reusing existing ZFS clone for persistence"
                            );
                            provider.prepare_writable_workspace_with_branch(
                                workspace_path,
                                mode,
                                existing_branch,
                            )
                        } else {
                            provider.prepare_writable_workspace(workspace_path, mode)
                        };

                        match result {
                            Ok(workspace) => {
                                tracing::info!(
                                    provider = "ZFS",
                                    mode = ?mode,
                                    branch_reused = branch_id.is_some(),
                                    "Successfully prepared ZFS workspace"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!("ZFS provider failed in {:?} mode: {}", mode, err);
                                continue;
                            }
                        }
                    }
                }
                return Err(anyhow::anyhow!(
                    "ZFS provider explicitly requested but not available"
                ));
            }
            #[cfg(not(feature = "zfs"))]
            {
                return Err(anyhow::anyhow!(
                    "ZFS provider requested but not compiled (missing 'zfs' feature)"
                ));
            }
        }
        FsProviderArg::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                tracing::info!("Trying Btrfs provider (explicitly requested)");
                let provider = ah_fs_snapshots::BtrfsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let modes_to_try = if capabilities.supports_cow_overlay {
                        vec![WorkingCopyMode::CowOverlay]
                    } else {
                        vec![WorkingCopyMode::InPlace]
                    };

                    for mode in modes_to_try {
                        tracing::debug!(
                            mode = ?mode,
                            branch_id = ?branch_id,
                            "Trying Btrfs workspace preparation mode"
                        );

                        // Use branch reuse if a branch_id was provided
                        let result = if let Some(existing_branch) = branch_id {
                            tracing::info!(
                                branch_id = %existing_branch,
                                "Reusing existing Btrfs subvolume for persistence"
                            );
                            provider.prepare_writable_workspace_with_branch(
                                workspace_path,
                                mode,
                                existing_branch,
                            )
                        } else {
                            provider.prepare_writable_workspace(workspace_path, mode)
                        };

                        match result {
                            Ok(workspace) => {
                                tracing::info!(
                                    provider = "Btrfs",
                                    mode = ?mode,
                                    branch_reused = branch_id.is_some(),
                                    "Successfully prepared Btrfs workspace"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!(
                                    "Btrfs provider failed in {:?} mode: {}",
                                    mode,
                                    err
                                );
                                continue;
                            }
                        }
                    }
                }
                return Err(anyhow::anyhow!(
                    "Btrfs provider explicitly requested but not available"
                ));
            }
            #[cfg(not(feature = "btrfs"))]
            {
                return Err(anyhow::anyhow!(
                    "Btrfs provider requested but not compiled (missing 'btrfs' feature)"
                ));
            }
        }
        FsProviderArg::Git => {
            #[cfg(feature = "git")]
            {
                tracing::info!("Trying Git provider (explicitly requested)");
                let provider = ah_fs_snapshots::GitProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let modes_to_try = vec![WorkingCopyMode::CowOverlay, WorkingCopyMode::InPlace];

                    for mode in modes_to_try {
                        tracing::debug!(
                            mode = ?mode,
                            branch_id = ?branch_id,
                            "Trying Git workspace preparation mode"
                        );

                        // Use branch reuse if a branch_id was provided
                        let result = if let Some(existing_branch) = branch_id {
                            tracing::info!(
                                branch_id = %existing_branch,
                                "Reusing existing Git worktree for persistence"
                            );
                            provider.prepare_writable_workspace_with_branch(
                                workspace_path,
                                mode,
                                existing_branch,
                            )
                        } else {
                            provider.prepare_writable_workspace(workspace_path, mode)
                        };

                        match result {
                            Ok(workspace) => {
                                tracing::info!(
                                    provider = "Git",
                                    mode = ?mode,
                                    branch_reused = branch_id.is_some(),
                                    "Successfully prepared Git workspace"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!("Git provider failed in {:?} mode: {}", mode, err);
                                continue;
                            }
                        }
                    }
                }
                return Err(anyhow::anyhow!(
                    "Git provider explicitly requested but not available"
                ));
            }
            #[cfg(not(feature = "git"))]
            {
                return Err(anyhow::anyhow!(
                    "Git provider requested but not compiled (missing 'git' feature)"
                ));
            }
        }
        FsProviderArg::Auto => {
            // Auto mode: Try providers in order of preference: AgentFS -> ZFS -> Btrfs -> Git
            tracing::info!(
                target: "ah::sandbox::provider",
                workspace_path = %workspace_path.display(),
                "Auto-detecting best available filesystem snapshot provider"
            );

            #[cfg(feature = "agentfs")]
            {
                tracing::debug!(
                    target: "ah::sandbox::agentfs",
                    "Probing AgentFS provider availability (auto mode)"
                );
                let provider = ah_fs_snapshots::AgentFsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                tracing::debug!(
                    target: "ah::sandbox::agentfs",
                    capability_score = capabilities.score,
                    supports_cow_overlay = capabilities.supports_cow_overlay,
                    "AgentFS capability probe result"
                );

                if capabilities.score > 0 {
                    let modes_to_try = if capabilities.supports_cow_overlay {
                        vec![WorkingCopyMode::CowOverlay]
                    } else {
                        vec![WorkingCopyMode::InPlace]
                    };

                    for mode in modes_to_try {
                        tracing::debug!(
                            target: "ah::sandbox::agentfs",
                            mode = ?mode,
                            "Trying AgentFS workspace preparation mode"
                        );
                        match provider.prepare_writable_workspace(workspace_path, mode) {
                            Ok(workspace) => {
                                tracing::info!(
                                    target: "ah::sandbox::agentfs",
                                    provider = "AgentFS",
                                    mode = ?mode,
                                    exec_path = %workspace.exec_path.display(),
                                    cleanup_token = %workspace.cleanup_token,
                                    transport = if cfg!(target_os = "linux") { "fuse" } else { "interpose" },
                                    agentfs_socket = ?agentfs_socket,
                                    "Successfully auto-selected AgentFS provider for sandbox"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!(
                                    target: "ah::sandbox::agentfs",
                                    mode = ?mode,
                                    error = %err,
                                    "AgentFS provider failed in this mode (auto-detect will try next provider)"
                                );
                                continue;
                            }
                        }
                    }
                }
            }

            #[cfg(feature = "zfs")]
            {
                tracing::debug!("Trying ZFS provider (auto mode)");
                let provider = ah_fs_snapshots::ZfsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let modes_to_try = if capabilities.supports_cow_overlay {
                        vec![WorkingCopyMode::CowOverlay]
                    } else {
                        vec![WorkingCopyMode::InPlace]
                    };

                    for mode in modes_to_try {
                        tracing::debug!(mode = ?mode, "Trying ZFS workspace preparation mode");
                        match provider.prepare_writable_workspace(workspace_path, mode) {
                            Ok(workspace) => {
                                tracing::info!(
                                    provider = "ZFS",
                                    mode = ?mode,
                                    "Successfully prepared ZFS workspace (auto-selected)"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!("ZFS provider failed in {:?} mode: {}", mode, err);
                                continue;
                            }
                        }
                    }
                }
            }

            #[cfg(feature = "btrfs")]
            {
                tracing::debug!("Trying Btrfs provider (auto mode)");
                let provider = ah_fs_snapshots::BtrfsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let modes_to_try = if capabilities.supports_cow_overlay {
                        vec![WorkingCopyMode::CowOverlay]
                    } else {
                        vec![WorkingCopyMode::InPlace]
                    };

                    for mode in modes_to_try {
                        tracing::debug!(mode = ?mode, "Trying Btrfs workspace preparation mode");
                        match provider.prepare_writable_workspace(workspace_path, mode) {
                            Ok(workspace) => {
                                tracing::info!(
                                    provider = "Btrfs",
                                    mode = ?mode,
                                    "Successfully prepared Btrfs workspace (auto-selected)"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!(
                                    "Btrfs provider failed in {:?} mode: {}",
                                    mode,
                                    err
                                );
                                continue;
                            }
                        }
                    }
                }
            }

            #[cfg(feature = "git")]
            {
                tracing::debug!("Trying Git provider (auto mode)");
                let provider = ah_fs_snapshots::GitProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let modes_to_try = vec![WorkingCopyMode::CowOverlay, WorkingCopyMode::InPlace];

                    for mode in modes_to_try {
                        tracing::debug!(mode = ?mode, "Trying Git workspace preparation mode");
                        match provider.prepare_writable_workspace(workspace_path, mode) {
                            Ok(workspace) => {
                                tracing::info!(
                                    provider = "Git",
                                    mode = ?mode,
                                    "Successfully prepared Git workspace (auto-selected)"
                                );
                                return Ok(workspace);
                            }
                            Err(err) => {
                                tracing::debug!("Git provider failed in {:?} mode: {}", mode, err);
                                continue;
                            }
                        }
                    }
                }
            }
        }
    }

    tracing::warn!(
        "No filesystem snapshot providers available; falling back to in-place workspace"
    );
    Ok(PreparedWorkspace {
        exec_path: workspace_path.to_path_buf(),
        working_copy: WorkingCopyMode::InPlace,
        provider: SnapshotProviderKind::Disable,
        cleanup_token: ah_fs_snapshots::generate_unique_id(),
    })
}

/// Create a sandbox instance configured from CLI parameters
#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub struct SandboxArgs<'a> {
    pub allow_network: bool,
    pub allow_containers: bool,
    pub allow_kvm: bool,
    pub seccomp: bool,
    pub seccomp_debug: bool,
    pub mount_rw: &'a [PathBuf],
    pub overlay: &'a [PathBuf],
    pub working_dir: Option<&'a Path>,
    /// Size limit for isolated /tmp tmpfs mount (e.g., "256m", "1G").
    /// Set to "0" to disable /tmp isolation entirely.
    /// Default: "256m"
    pub tmpfs_size: Option<&'a str>,
}

// New API with single config struct to reduce argument count
#[cfg(target_os = "linux")]
#[allow(unexpected_cfgs)] // seccomp feature may not be defined in all configurations
pub fn create_sandbox(args: SandboxArgs) -> Result<sandbox_core::Sandbox> {
    use sandbox_core::NamespaceConfig;

    // Create namespace config with network namespace enabled by default for isolation
    // Network namespace provides: loopback only by default, no access to host network
    // When allow_network is true, slirp4netns will provide internet access
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true, // Network isolation enabled by default
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let mut sandbox = sandbox_core::Sandbox::with_namespace_config(namespace_config);

    #[allow(unexpected_cfgs)]
    #[cfg(not(feature = "seccomp"))]
    let _ = (args.seccomp, args.seccomp_debug);

    sandbox = sandbox.with_default_cgroups();

    // If allow_network is true, configure network manager for internet access via slirp4netns
    // If false (default), network is isolated (loopback only)
    if args.allow_network {
        // Configure network manager with internet access enabled
        let net_config = sandbox_core::NetworkConfig {
            allow_internet: true,
            target_pid: None, // Will be set by the process manager
            slirp4netns_path: None,
            disable_ipv6: false,
            mtu: Some(1500),
            cidr: None,
        };
        sandbox = sandbox.with_network(net_config);
    }

    #[allow(unexpected_cfgs)]
    #[cfg(feature = "seccomp")]
    if args.seccomp {
        let root_dir = working_dir
            .map(|dir| dir.to_path_buf())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));

        let seccomp_config = sandbox_seccomp::SeccompConfig {
            debug_mode: args.seccomp_debug,
            supervisor_tx: None,
            root_dir,
        };
        sandbox = sandbox.with_seccomp(seccomp_config);
    }

    if args.allow_containers || args.allow_kvm {
        if args.allow_containers && args.allow_kvm {
            sandbox = sandbox.with_container_and_vm_devices();
        } else if args.allow_containers {
            sandbox = sandbox.with_container_devices();
        } else if args.allow_kvm {
            sandbox = sandbox.with_vm_devices();
        }
    }

    let mut fs_config = sandbox_core::FilesystemConfig::default();

    if let Some(dir) = args.working_dir {
        fs_config.working_dir = Some(dir.to_string_lossy().to_string());
    }

    for path in args.mount_rw {
        let path_str = path.to_string_lossy().to_string();
        fs_config.bind_mounts.push((path_str.clone(), path_str.clone()));
    }

    for path in args.overlay {
        fs_config.overlay_paths.push(path.to_string_lossy().to_string());
    }

    sandbox = sandbox.with_filesystem(fs_config);

    Ok(sandbox)
}

// Backward-compatible wrapper retained temporarily for callers; marked deprecated to encourage migration.
#[cfg(target_os = "linux")]
#[deprecated(since = "0.1.0", note = "Use create_sandbox(SandboxArgs) instead")]
#[allow(clippy::too_many_arguments)] // Deprecated function
pub fn create_sandbox_from_args(
    allow_network: bool,
    allow_containers: bool,
    allow_kvm: bool,
    seccomp: bool,
    seccomp_debug: bool,
    mount_rw: &[PathBuf],
    overlay: &[PathBuf],
    working_dir: Option<&Path>,
) -> Result<sandbox_core::Sandbox> {
    create_sandbox(SandboxArgs {
        allow_network,
        allow_containers,
        allow_kvm,
        seccomp,
        seccomp_debug,
        mount_rw,
        overlay,
        working_dir,
        tmpfs_size: None, // Use default
    })
}

/// Create a macOS sandbox configuration (returns launcher arguments)
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
pub struct MacosSandboxArgs<'a> {
    pub allow_network: bool,
    pub mount_rw: &'a [PathBuf],
    pub working_dir: Option<&'a Path>,
}

#[cfg(target_os = "macos")]
pub fn create_macos_sandbox(args: MacosSandboxArgs) -> Result<MacosSandboxConfig> {
    // Build SBPL profile with default deny and explicit allowances
    let mut builder = SbplBuilder::new()
        .allow_read_subpath("/") // Allow reading everything (read-only baseline)
        .allow_write_subpath("/tmp") // Allow writing to temp directory (symlink)
        .allow_write_subpath("/private/tmp") // Allow writing to actual temp directory
        .harden_process_info() // Deny global process info, allow self
        // .allow_signal_same_group()  // Allow signals within same group - generates invalid SBPL
        .deny_apple_events() // Deny Apple Events
        .deny_mach_lookup() // Deny Mach service lookups
        .allow_process_fork(); // Allow spawning child processes inside sandbox

    // Add explicit write allowances
    for path in args.mount_rw {
        if let Some(path_str) = path.to_str() {
            builder = builder.allow_write_subpath(path_str);
        }
    }

    // Add working directory write allowance if specified
    if let Some(wd) = args.working_dir {
        if let Some(wd_str) = wd.to_str() {
            builder = builder.allow_write_subpath(wd_str);
        }
    }

    // Allow network if requested
    if args.allow_network {
        builder = builder.allow_network();
    }

    Ok(MacosSandboxConfig {
        sbpl_builder: builder,
        working_dir: args.working_dir.map(|p| p.to_path_buf()),
    })
}

// Backward-compatible wrapper (deprecated) to ease migration.
#[cfg(target_os = "macos")]
#[deprecated(
    since = "0.1.0",
    note = "Use create_macos_sandbox(MacosSandboxArgs) instead"
)]
#[allow(clippy::too_many_arguments)]
pub fn create_sandbox_from_args(
    allow_network: bool,
    _allow_containers: bool,
    _allow_kvm: bool,
    _seccomp: bool,
    _seccomp_debug: bool,
    mount_rw: &[PathBuf],
    _overlay: &[PathBuf],
    working_dir: Option<&Path>,
) -> Result<MacosSandboxConfig> {
    create_macos_sandbox(MacosSandboxArgs {
        allow_network,
        mount_rw,
        working_dir,
    })
}

/// Configure a macOS launcher with standard sandbox rules
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
pub fn configure_macos_launcher(
    command: Vec<String>,
    allow_network: bool,
    working_dir: Option<&std::path::Path>,
    root: Option<&std::path::Path>,
    mount_rw: &[PathBuf],
    mmap_exec_policy: ah_macos_launcher::MmapExecPolicy,
    mmap_exec_allowlist: &[String],
    extra_allow_rw: &[PathBuf],
    unix_connect_paths: &[PathBuf],
) -> ah_macos_launcher::LauncherConfig {
    use ah_macos_launcher::LauncherConfig;

    let mut config = LauncherConfig::new(command)
        .allow_network(allow_network)
        .harden_process(true)
        .mmap_exec_policy(mmap_exec_policy)
        // Needed for AF_UNIX socket metadata access used by the interpose daemon handshake.
        .allow_file_map();

    if let Some(root) = root {
        let root_string = root.to_string_lossy().to_string();
        // Scope read/write to the chroot root rather than "/".
        config = config
            .root(root_string.clone())
            .workdir("/".to_string())
            .allow_read(root_string.clone())
            .allow_write(root_string.clone());
    }

    // Add working directory allowance if specified
    if let Some(wd) = working_dir {
        let wd_string = wd.to_string_lossy().to_string();
        config = config.workdir(wd_string.clone()).allow_write(wd_string);
    }

    // Add explicit read/write allowances for runtime/socket paths needed by the shim
    for p in extra_allow_rw {
        if let Some(p_str) = p.to_str() {
            config = config.allow_read(p_str).allow_write(p_str);
        }
    }

    // Add basic read/write/exec allowances
    config = config
        .allow_read("/")
        .allow_write("/tmp")
        .allow_write("/private/tmp")
        .allow_exec("/bin")
        .allow_exec("/usr/bin")
        .allow_exec("/usr/local/bin")
        .allow_exec("/usr/lib")
        .allow_exec("/System/Library");

    // Add Nix store allowance if it exists (needed for dev environments)
    if std::path::Path::new("/nix/store").exists() {
        config = config.allow_exec("/nix/store");
    }

    // Add Python and related paths if available (useful for Python-based agents)
    if let Ok(python_path) = std::env::var("PYTHON") {
        if let Some(parent) = std::path::Path::new(&python_path).parent() {
            if let Some(parent_str) = parent.to_str() {
                config = config.allow_exec(parent_str);
            }
        }
    }

    // Add extra writable mounts
    for path in mount_rw {
        if let Some(path_str) = path.to_str() {
            config = config.allow_write(path_str);
        }
    }

    for socket_path in unix_connect_paths {
        if let Some(sock_str) = socket_path.to_str() {
            config = config.allow_unix_socket(sock_str);
        }
    }

    if let ah_macos_launcher::MmapExecPolicy::DenyWithAllowlist = mmap_exec_policy {
        config = config.mmap_exec_allowlist(mmap_exec_allowlist.iter().cloned());
    }

    config
}

/// Discover a SIP-safe tools directory for sandbox PATH overrides.
#[cfg(target_os = "macos")]
fn discover_sandbox_tools_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("AH_SANDBOX_TOOLS_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    if let Some(default_dir) = option_env!("AH_SANDBOX_TOOLS_DIR_DEFAULT") {
        if !default_dir.is_empty() {
            return Some(PathBuf::from(default_dir));
        }
    }

    // Fallback for dev shells where the wrapper did not set AH_SANDBOX_TOOLS_DIR:
    // attempt to locate a nix-store sandbox-tools package. This keeps mac interpose
    // tests working even when the binary is built directly with `cargo build`.
    if let Ok(entries) = std::fs::read_dir("/nix/store") {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) {
                if name.contains("sandbox-tools") && !name.ends_with(".drv") {
                    return Some(path);
                }
            }
        }
    }

    None
}

/// Resolve the executable path of `candidate` using the provided PATH string.
#[cfg(target_os = "macos")]
fn resolve_command_path(candidate: &str, path_var: &str) -> Option<PathBuf> {
    if candidate.contains('/') {
        return Some(PathBuf::from(candidate));
    }

    for dir in path_var.split(':').filter(|s| !s.is_empty()) {
        let cand = PathBuf::from(dir).join(candidate);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn is_executable_file(path: &Path) -> bool {
    if let Ok(meta) = std::fs::metadata(path) {
        if !meta.is_file() {
            return false;
        }
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    false
}

#[cfg(target_os = "macos")]
fn common_prefix_path(a: &Path, b: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    for (comp_a, comp_b) in a.components().zip(b.components()) {
        if comp_a == comp_b {
            prefix.push(comp_a.as_os_str());
        } else {
            break;
        }
    }

    if prefix.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        prefix
    }
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
struct SessionServer {
    _tmpdir: tempfile::TempDir,
    socket_path: PathBuf,
    exit_rx: std::sync::mpsc::Receiver<i32>,
    handle: std::thread::JoinHandle<()>,
    tx: std::sync::mpsc::Sender<ah_core::task_manager_wire::TaskManagerMessage>,
    followers: std::sync::Arc<std::sync::Mutex<Vec<std::os::unix::net::UnixStream>>>,
    backlog: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
}

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct SessionSender {
    tx: std::sync::mpsc::Sender<ah_core::task_manager_wire::TaskManagerMessage>,
}

#[cfg(target_os = "macos")]
impl SessionSender {
    fn send(&self, msg: ah_core::task_manager_wire::TaskManagerMessage) {
        let _ = self.tx.send(msg);
    }
}

#[cfg(target_os = "macos")]
fn current_winsize() -> Option<(u16, u16)> {
    use std::mem::MaybeUninit;

    let mut ws = MaybeUninit::<libc::winsize>::zeroed();
    // Safety: ioctl fills the winsize struct when the call succeeds.
    let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, ws.as_mut_ptr()) };
    if rc == 0 {
        let ws = unsafe { ws.assume_init() };
        if ws.ws_col > 0 && ws.ws_row > 0 {
            return Some((ws.ws_col, ws.ws_row));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn spawn_signal_forwarder(sender: SessionSender) {
    std::thread::spawn(move || {
        if let Ok(mut signals) = Signals::new([SIGINT, SIGTERM, SIGQUIT]) {
            for sig in signals.forever() {
                sender.send(ah_core::task_manager_wire::TaskManagerMessage::Signal(
                    sig as u32,
                ));
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn spawn_resize_forwarder(sender: SessionSender) {
    // Send an initial size eagerly so the daemon can configure the PTY.
    if let Some((cols, rows)) = current_winsize() {
        sender.send(ah_core::task_manager_wire::TaskManagerMessage::PtyResize((
            cols, rows,
        )));
    }

    std::thread::spawn(move || {
        if let Ok(mut signals) = Signals::new([SIGWINCH]) {
            for _ in signals.forever() {
                if let Some((cols, rows)) = current_winsize() {
                    sender.send(ah_core::task_manager_wire::TaskManagerMessage::PtyResize((
                        cols, rows,
                    )));
                }
            }
        }
    });
}

#[cfg(target_os = "macos")]
impl SessionServer {
    fn start() -> Result<Self> {
        use std::os::unix::net::UnixListener;
        let tmpdir = tempfile::tempdir().context("session socket tempdir")?;
        let socket_path = tmpdir.path().join("session.sock");
        let listener = UnixListener::bind(&socket_path).context("bind session socket")?;
        let (tx, rx) = std::sync::mpsc::channel::<i32>();
        let (msg_tx, msg_rx) =
            std::sync::mpsc::channel::<ah_core::task_manager_wire::TaskManagerMessage>();
        let followers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let backlog: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

        let followers_for_return = followers.clone();
        let backlog_for_return = backlog.clone();
        let handle = std::thread::spawn(move || {
            use std::io::Write;
            // First connection is the daemon (producer); additional connections are followers.
            let mut daemon_writer: Option<std::os::unix::net::UnixStream> = None;
            // Single receiver consumed once daemon connects.
            let mut ctrl_rx = Some(msg_rx);
            while let Ok((mut stream, _)) = listener.accept() {
                let mut is_daemon = false;
                if daemon_writer.is_none() {
                    // Treat first connector as daemon.
                    is_daemon = true;
                    daemon_writer = stream.try_clone().ok();
                    if let (Some(mut writer_stream), Some(rx_inner)) = (
                        daemon_writer.as_ref().and_then(|w| w.try_clone().ok()),
                        ctrl_rx.take(),
                    ) {
                        std::thread::spawn(move || {
                            while let Ok(msg) = rx_inner.recv() {
                                let framed = msg.to_length_prefixed_bytes();
                                if writer_stream.write_all(&framed).is_err() {
                                    break;
                                }
                            }
                        });
                    }
                }

                // If this is a follower, send backlog immediately.
                if !is_daemon {
                    if let Ok(guard) = backlog.lock() {
                        for frame in guard.iter() {
                            let _ = stream.write_all(frame);
                        }
                    }
                    followers.lock().unwrap().push(stream.try_clone().expect("clone follower"));
                }

                // Reader loop for this stream.
                let followers_ref = followers.clone();
                let backlog_ref = backlog.clone();
                let tx_exit = tx.clone();
                std::thread::spawn(move || {
                    loop {
                        match read_task_message(&mut stream) {
                            Ok(ref frame @ ah_core::task_manager_wire::TaskManagerMessage::CommandChunk(ref chunk)) => {
                                {
                                    let mut bg = backlog_ref.lock().unwrap();
                                    bg.push(frame.to_length_prefixed_bytes());
                                }
                                if chunk.stream == 0 {
                                    let _ = std::io::stdout().write_all(&chunk.data);
                                    let _ = std::io::stdout().flush();
                                } else {
                                    let _ = std::io::stderr().write_all(&chunk.data);
                                    let _ = std::io::stderr().flush();
                                }
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(&frame.to_length_prefixed_bytes());
                                }
                            }
                            Ok(ref frame @ ah_core::task_manager_wire::TaskManagerMessage::PtyData(ref buf)) => {
                                {
                                    let mut bg = backlog_ref.lock().unwrap();
                                    bg.push(frame.to_length_prefixed_bytes());
                                }
                                let _ = std::io::stdout().write_all(buf);
                                let _ = std::io::stdout().flush();
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(&frame.to_length_prefixed_bytes());
                                }
                            }
                            Ok(ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(code)) => {
                                let _ = tx_exit.send(code as i32);
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(
                                        &ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(code)
                                            .to_length_prefixed_bytes(),
                                    );
                                }
                                break;
                            }
                            Ok(other) => {
                                // Forward other frames (resize/signal) to followers for consistency.
                                let framed = other.to_length_prefixed_bytes();
                                {
                                    let mut bg = backlog_ref.lock().unwrap();
                                    bg.push(framed.clone());
                                }
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(&framed);
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
        });

        Ok(Self {
            _tmpdir: tmpdir,
            socket_path,
            exit_rx: rx,
            handle,
            tx: msg_tx,
            followers: followers_for_return,
            backlog: backlog_for_return,
        })
    }

    fn wait_exit(self, fallback: i32) -> i32 {
        use std::time::Duration;
        let status = self.exit_rx.recv_timeout(Duration::from_secs(20)).unwrap_or(fallback);
        let _ = self.handle.join();
        status
    }

    fn clone_for_send(&self) -> SessionSender {
        SessionSender {
            tx: self.tx.clone(),
        }
    }
}

#[cfg(target_os = "macos")]
fn read_task_message(
    stream: &mut std::os::unix::net::UnixStream,
) -> std::io::Result<ah_core::task_manager_wire::TaskManagerMessage> {
    use ah_core::task_manager_wire::TaskManagerMessage;
    use std::io::Read;
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    TaskManagerMessage::from_ssz_bytes(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{:?}", e)))
}

#[cfg(target_os = "macos")]
fn build_macos_launch_request(
    command: &[String],
    env_vars: &[(String, String)],
    workdir: Option<&Path>,
    chroot_root: Option<&Path>,
    launcher_config: &ah_macos_launcher::LauncherConfig,
    session_socket: Option<&Path>,
) -> Result<MacosLaunchRequest> {
    use std::os::unix::ffi::OsStrExt;

    // Trim environment to a minimal, deterministic allowlist to keep the daemon
    // launch payload small and avoid leaking host-specific noise.
    fn filter_env(env: &[(String, String)]) -> Vec<(String, String)> {
        const ALLOWED_KEYS: &[&str] = &[
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "TMPDIR",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TERM",
            "PWD",
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
            "DYLD_FALLBACK_LIBRARY_PATH",
            "AH_SANDBOX_TOOLS_DIR",
            "AH_SANDBOX_CHROOT_ROOT",
            "AGENTFS_INTERPOSE_SOCKET",
            "AGENTFS_INTERPOSE_RUNTIME_DIR",
            "AGENTFS_BRANCH_ID",
            "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
            "XDG_RUNTIME_DIR",
        ];

        env.iter()
            .filter(|(k, _)| {
                ALLOWED_KEYS.contains(&k.as_str())
                    || k.starts_with("AH_")
                    || k.starts_with("AGENTFS_")
                    || k.starts_with("NIX_")
            })
            .cloned()
            .collect()
    }

    let filtered_env = filter_env(env_vars);

    let argv: Vec<Vec<u8>> = command.iter().map(|s| s.as_bytes().to_vec()).collect();
    let env: Vec<(Vec<u8>, Vec<u8>)> = filtered_env
        .iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect();

    let allow_read = launcher_config.allow_read.iter().map(|s| s.as_bytes().to_vec()).collect();
    let allow_write = launcher_config.allow_write.iter().map(|s| s.as_bytes().to_vec()).collect();
    let allow_exec = launcher_config.allow_exec.iter().map(|s| s.as_bytes().to_vec()).collect();
    let allow_unix_sockets = launcher_config
        .allow_unix_sockets
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let mmap_exec_allowlist = launcher_config
        .mmap_exec_allowlist
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let mmap_exec_policy = match launcher_config.mmap_exec_policy {
        ah_macos_launcher::MmapExecPolicy::Allow => 0,
        ah_macos_launcher::MmapExecPolicy::DenyWithAllowlist => 1,
        ah_macos_launcher::MmapExecPolicy::Deny => 2,
    };

    let workdir_bytes = workdir
        .unwrap_or_else(|| std::path::Path::new("/"))
        .as_os_str()
        .as_bytes()
        .to_vec();
    let chroot_bytes = chroot_root.map(|p| p.as_os_str().as_bytes().to_vec()).unwrap_or_default();
    let use_pty_mode = session_socket.is_some();
    let session_socket: Vec<u8> =
        session_socket.map(|p| p.as_os_str().as_bytes().to_vec()).unwrap_or_default();

    // Testing escape hatches: allow disabling seatbelt and chroot via env to
    // isolate PTY/data-plane issues without sandbox policy noise.
    let apply_seatbelt = std::env::var("AH_MACOS_DISABLE_SEATBELT")
        .map(|v| v != "1" && v.to_lowercase() != "true")
        .unwrap_or(true);
    let apply_chroot = std::env::var("AH_MACOS_DISABLE_CHROOT")
        .map(|v| v != "1" && v.to_lowercase() != "true")
        .unwrap_or(true);

    // Prefer PTY mode when a session socket is available to provide proper
    // line discipline, resize handling, and follower replay. Fall back to 3-FD
    // passthrough when no session socket is requested.
    let (stdio_mode, fd_count) = if use_pty_mode { (2u8, 1u8) } else { (1u8, 3u8) };

    Ok(MacosLaunchRequest {
        argv,
        env,
        workdir: workdir_bytes,
        chroot: chroot_bytes,
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
        allow_read,
        allow_write,
        allow_exec,
        allow_unix_sockets,
        allow_network: launcher_config.allow_network,
        allow_file_map: launcher_config.allow_file_map,
        mmap_exec_policy,
        mmap_exec_allowlist,
        harden_process: launcher_config.harden_process,
        apply_seatbelt,
        session_socket,
        stdio_mode,
        fd_count,
        apply_chroot,
    })
}

#[cfg(target_os = "macos")]
fn launch_via_daemon(request: MacosLaunchRequest, session_server: SessionServer) -> Result<()> {
    use std::io::Read;
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    match std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        Ok(path) => {
            tracing::info!(target: "ah_cli::sandbox", socket = %path, "Using macOS snapshots daemon socket")
        }
        Err(_) => {
            tracing::info!(target: "ah_cli::sandbox", "Using default macOS snapshots daemon socket")
        }
    }

    // Forward terminal signals and resizes to the daemon so the child sees
    // Ctrl+C/Ctrl+\\ and window size changes just like a local process.
    let signal_session = session_server.clone_for_send();
    spawn_signal_forwarder(signal_session);
    let resize_session = session_server.clone_for_send();
    spawn_resize_forwarder(resize_session);

    // Forward stdin to daemon via session socket in the background.
    let input_session = session_server.clone_for_send();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 {
                break;
            }
            input_session.send(ah_core::task_manager_wire::TaskManagerMessage::InjectInput(
                buf[..n].to_vec(),
            ));
        }
    });

    let client = DaemonClient::new();
    let stdio_mode = request.stdio_mode;
    let result = if stdio_mode == 1 {
        let fds: [std::os::unix::io::RawFd; 3] = [
            unsafe { libc::dup(std::io::stdin().as_raw_fd()) },
            unsafe { libc::dup(std::io::stdout().as_raw_fd()) },
            unsafe { libc::dup(std::io::stderr().as_raw_fd()) },
        ];
        client.launch_agentfs_sandbox_with_fds(request, &fds)?
    } else {
        client.launch_agentfs_sandbox(request)?
    };

    std::io::stdout().write_all(&result.stdout)?;
    std::io::stderr().write_all(&result.stderr)?;

    let fallback_status: i32 = if result.status == u32::MAX {
        -1
    } else {
        result.status as i32
    };

    let status_code = session_server.wait_exit(fallback_status);

    if status_code == 0 {
        Ok(())
    } else {
        Err(anyhow::anyhow!(format!(
            "daemon-launched process exited with status {status}",
            status = status_code
        )))
    }
}

/// Prefer the sandbox-tools binary for SIP-protected commands so DYLD shim injection works.
#[cfg(target_os = "macos")]
fn rewrite_command_with_sandbox_tools(
    mut command: Vec<String>,
    tools_dir: Option<&Path>,
    original_path: &str,
) -> Vec<String> {
    let tools_dir = match tools_dir {
        Some(dir) => dir,
        None => return command,
    };

    if command.is_empty() {
        return command;
    }

    let resolved = resolve_command_path(&command[0], original_path);
    let is_sip_tool = resolved
        .as_ref()
        .map(|p| p.starts_with("/bin") || p.starts_with("/usr/bin"))
        .unwrap_or(false);

    if is_sip_tool {
        if let Some(name) = resolved
            .as_ref()
            .and_then(|p| p.file_name())
            .or_else(|| Path::new(&command[0]).file_name())
        {
            let candidate = tools_dir.join("bin").join(name);
            if is_executable_file(&candidate) {
                command[0] = candidate.to_string_lossy().into_owned();
            }
        }
    }

    command
}

#[cfg(target_os = "macos")]
fn mirror_absolute_path(chroot_root: &Path, abs_target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::symlink;

    // abs_target like /Users/…/workspace
    let mut cursor = PathBuf::from(chroot_root);
    // skip root component
    for comp in abs_target.components() {
        match comp {
            std::path::Component::RootDir => continue,
            std::path::Component::Normal(c) => {
                cursor.push(c);
            }
            _ => continue,
        }
    }

    if let Some(parent) = cursor.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if cursor.exists() {
        return Ok(());
    }

    // create a symlink at the absolute path inside chroot pointing to "/" (chroot root)
    symlink("/", &cursor)
}

/// Locate the AgentFS interpose shim dylib produced by the workspace build.
/// We mirror the search strategy used by the interpose e2e tests: prefer
/// `target/<profile>/libagentfs_interpose_shim.dylib`, then fall back to
/// `target/<profile>/deps/`.
#[cfg(target_os = "macos")]
fn find_agentfs_interpose_shim() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&profile);

    let direct = root.join("libagentfs_interpose_shim.dylib");
    if direct.exists() {
        return Some(direct);
    }

    let deps_dir = root.join("deps");
    if let Ok(entries) = std::fs::read_dir(&deps_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) {
                if name.starts_with("libagentfs_interpose_shim") && name.ends_with(".dylib") {
                    return Some(path);
                }
            }
        }
    }

    None
}

/// Configuration for macOS sandbox
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct MacosSandboxConfig {
    pub sbpl_builder: SbplBuilder,
    pub working_dir: Option<PathBuf>,
}

/// Create a sandbox instance configured from CLI parameters (non-Linux stub)
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(clippy::too_many_arguments)]
pub fn create_sandbox_from_args(
    _allow_network: bool,
    _allow_containers: bool,
    _allow_kvm: bool,
    _seccomp: bool,
    _seccomp_debug: bool,
    _mount_rw: &[PathBuf],
    _overlay: &[PathBuf],
    _working_dir: Option<&Path>,
) -> Result<()> {
    Err(anyhow::anyhow!(
        "Sandbox functionality is only available on Linux and macOS"
    ))
}

fn cleanup_prepared_workspace(
    workspace_path: &Path,
    provider_kind: SnapshotProviderKind,
    cleanup_token: &str,
) {
    if provider_kind == SnapshotProviderKind::Disable {
        // No provider resources were allocated; nothing to clean up.
        return;
    }

    match ah_fs_snapshots::provider_for(workspace_path) {
        Ok(provider) => {
            if let Err(err) = provider.cleanup(cleanup_token) {
                tracing::warn!(
                    cleanup_token = cleanup_token,
                    error = %err,
                    "Failed to cleanup sandbox workspace"
                );
            }
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Unable to clean up sandbox workspace (provider lookup failed)"
            );
        }
    }
}

/// Parse a boolean flag string (yes/no, true/false, 1/0)
pub fn parse_bool_flag(s: &str) -> Result<bool> {
    match s.to_lowercase().as_str() {
        "yes" | "true" | "1" => Ok(true),
        "no" | "false" | "0" => Ok(false),
        _ => Err(anyhow::anyhow!(
            "Invalid boolean value: '{}'. Expected yes/no, true/false, or 1/0",
            s
        )),
    }
}

/// Find the AgentFS FUSE mount root by walking up from a path looking for `.agentfs/control`.
///
/// This is used for the bind-mount approach (F18) to determine the mount root when
/// configuring the AgentFS overlay. The mount root is needed to validate that the
/// FUSE mount is accessible and to set up the bind mount correctly.
///
/// Returns `None` if no AgentFS control file is found.
#[cfg(target_os = "linux")]
fn find_agentfs_mount_root(start_path: &Path) -> Option<PathBuf> {
    let mut cursor = start_path;
    loop {
        let control_path = cursor.join(".agentfs").join("control");
        if control_path.exists() {
            return Some(cursor.to_path_buf());
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)] // tests use println!/eprintln! for diagnostics
    use super::*;

    #[test]
    fn test_parse_bool_flag() {
        assert!(parse_bool_flag("yes").unwrap());
        assert!(parse_bool_flag("true").unwrap());
        assert!(parse_bool_flag("1").unwrap());
        assert!(!parse_bool_flag("no").unwrap());
        assert!(!parse_bool_flag("false").unwrap());
        assert!(!parse_bool_flag("0").unwrap());
        assert!(parse_bool_flag("invalid").is_err());
    }

    #[test]
    fn test_sandbox_filesystem_isolation_cli_integration() {
        // Skip this test in CI environments where filesystem snapshot providers may not be available
        if std::env::var("CI").is_ok() {
            println!("⚠️  Skipping sandbox filesystem isolation test in CI environment");
            return;
        }
        // Integration test for `ah agent sandbox` command CLI functionality
        // This tests that the sandbox command accepts parameters and attempts execution
        use std::process::Command;

        // Build path to the ah binary (similar to the task integration tests)
        let cargo_manifest_dir = env!("CARGO_MANIFEST_DIR");
        let binary_path = if cargo_manifest_dir.contains("/crates/") {
            std::path::Path::new(&cargo_manifest_dir).join("../../target/debug/ah")
        } else {
            std::path::Path::new(&cargo_manifest_dir).join("target/debug/ah")
        };

        // Test 1: Basic sandbox command parsing and execution attempt
        let mut cmd = Command::new(&binary_path);
        cmd.args([
            "agent",
            "sandbox",
            "--type",
            "local",
            "--allow-network",
            "no",
            "--fs-snapshots",
            "auto",
            "--",
            "echo",
            "sandbox test",
        ]);

        let output = cmd.output().expect("Failed to run ah agent sandbox command");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        println!("Sandbox command stdout: {}", stdout);
        if !stderr.is_empty() {
            println!("Sandbox command stderr: {}", stderr);
        }

        // The command should attempt to run (may fail due to missing FS providers or permissions)
        // We're testing that the CLI accepts the parameters and attempts execution
        if !output.status.success() {
            // Common expected failures in test environments:
            // - No filesystem snapshot providers available
            // - Insufficient permissions for sandboxing
            // - Missing kernel features
            assert!(
                stderr.contains("Failed to prepare sandbox workspace")
                    || stderr.contains("No filesystem snapshot provider")
                    || stderr.contains("permission denied")
                    || stderr.contains("Operation not permitted")
                    || stderr
                        .contains("Sandbox functionality is only available on Linux and macOS"),
                "Unexpected failure: stdout={}, stderr={}",
                stdout,
                stderr
            );
            println!(
                "⚠️  Sandbox command failed as expected in test environment (missing providers/permissions)"
            );
        } else {
            println!("✅ Sandbox command executed successfully");
            // Verify the expected output from the echo command
            assert!(
                stdout.contains("sandbox test"),
                "Expected 'sandbox test' in output, got: {}",
                stdout
            );
        }

        // Test 2: Invalid sandbox type rejection
        let mut cmd_invalid = Command::new(&binary_path);
        cmd_invalid.args([
            "agent",
            "sandbox",
            "--type",
            "invalid-type",
            "--fs-snapshots",
            "auto",
            "--",
            "echo",
            "test",
        ]);

        let output_invalid = cmd_invalid.output().expect("Failed to run invalid sandbox command");
        assert!(
            !output_invalid.status.success(),
            "Invalid sandbox type should be rejected"
        );

        let stderr_invalid = String::from_utf8_lossy(&output_invalid.stderr);
        assert!(
            stderr_invalid.contains("Only 'local' sandbox type is currently supported"),
            "Should reject invalid sandbox type: {}",
            stderr_invalid
        );

        println!("✅ CLI integration test for `ah agent sandbox` command completed");
        println!("   This test verifies that:");
        println!("   1. `ah agent sandbox` accepts CLI parameters");
        println!("   2. Invalid sandbox types are properly rejected");
        println!("   3. Command attempts execution (may fail in test environments)");
        println!(
            "   Note: Full sandbox execution requires ZFS/Btrfs/AgentFS providers and proper permissions"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn session_server_forwards_control_frames() {
        use ah_core::task_manager_wire::TaskManagerMessage;
        use std::os::unix::net::UnixStream;

        let server = SessionServer::start().expect("session server");
        let path = server.socket_path.clone();
        let sender = server.clone_for_send();

        let reader = std::thread::spawn(move || {
            let mut stream = UnixStream::connect(path).expect("connect session socket");
            let first = read_task_message(&mut stream).expect("first frame");
            let second = read_task_message(&mut stream).expect("second frame");
            (first, second)
        });

        sender.send(TaskManagerMessage::PtyResize((123, 45)));
        sender.send(TaskManagerMessage::Signal(libc::SIGTERM as u32));

        let (first, second) = reader.join().expect("reader thread");
        match first {
            TaskManagerMessage::PtyResize((c, r)) => {
                assert_eq!(c, 123);
                assert_eq!(r, 45);
            }
            other => panic!("unexpected first frame {:?}", other),
        }
        match second {
            TaskManagerMessage::Signal(sig) => assert_eq!(sig as i32, libc::SIGTERM),
            other => panic!("unexpected second frame {:?}", other),
        }
    }

    #[cfg(target_os = "macos")]
    fn create_exec_stub(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rewrite_command_uses_sandbox_tools_for_sip_binary() {
        let temp = tempfile::tempdir().unwrap();
        let tools_bin = temp.path().join("bin");
        std::fs::create_dir_all(&tools_bin).unwrap();
        let sandbox_bash = create_exec_stub(&tools_bin, "bash");

        let rewritten = rewrite_command_with_sandbox_tools(
            vec!["/bin/bash".into(), "-c".into(), "echo".into()],
            Some(temp.path()),
            "/bin:/usr/bin",
        );

        assert_eq!(rewritten[0], sandbox_bash.to_string_lossy());
        assert_eq!(rewritten[1], "-c");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rewrite_command_leaves_non_sip_binary_intact() {
        let temp = tempfile::tempdir().unwrap();
        let homebrew_bin = temp.path().join("homebrew").join("bin");
        std::fs::create_dir_all(&homebrew_bin).unwrap();
        create_exec_stub(&homebrew_bin, "bash");

        let rewritten = rewrite_command_with_sandbox_tools(
            vec!["bash".into()],
            Some(temp.path()),
            &format!("{}:/bin", homebrew_bin.to_string_lossy()),
        );

        assert_eq!(rewritten[0], "bash");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn discover_sandbox_tools_dir_finds_nix_store_bundle() {
        // Skip if no sandbox-tools package is present (e.g., CI without nix store)
        if !std::path::Path::new("/nix/store").exists() {
            return;
        }

        let dir = discover_sandbox_tools_dir();
        if let Some(path) = dir {
            assert!(
                path.to_string_lossy().contains("sandbox-tools"),
                "expected sandbox-tools path, got {}",
                path.display()
            );
        } else {
            panic!("sandbox-tools dir not discovered from /nix/store");
        }
    }

    #[test]
    fn test_sandbox_workspace_agentfs() {
        // Skip this test on non-macOS platforms since AgentFS is macOS-specific
        if !cfg!(target_os = "macos") {
            println!("⚠️  Skipping AgentFS sandbox test on non-macOS platform");
            return;
        }

        // Skip this test in CI environments where AgentFS harness may not be available
        if std::env::var("CI").is_ok() {
            println!("⚠️  Skipping AgentFS sandbox test in CI environment");
            return;
        }
        // Test the new --fs-provider and --agentfs-socket flags
        // This test exercises the end-to-end sandbox command with AgentFS provider
        use std::process::Command;

        // Build path to the ah binary
        let cargo_manifest_dir = env!("CARGO_MANIFEST_DIR");
        let binary_path = if cargo_manifest_dir.contains("/crates/") {
            std::path::Path::new(&cargo_manifest_dir).join("../../target/debug/ah")
        } else {
            std::path::Path::new(&cargo_manifest_dir).join("target/debug/ah")
        };

        // Test 1: AgentFS provider explicitly requested (may fail if not available)
        let mut cmd = Command::new(&binary_path);
        cmd.args([
            "agent",
            "sandbox",
            "--fs-snapshots",
            "agentfs",
            "--",
            "echo",
            "agentfs test",
        ]);

        let output = cmd.output().expect("Failed to run ah agent sandbox with agentfs command");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        println!("AgentFS sandbox stdout: {}", stdout);
        if !stderr.is_empty() {
            println!("AgentFS sandbox stderr: {}", stderr);
        }

        // The command should attempt to run (may fail due to missing AgentFS support or permissions)
        if !output.status.success() {
            // Common expected failures in test environments:
            // - AgentFS provider not available or not compiled
            // - Insufficient permissions for sandboxing
            // - Missing kernel features
            assert!(
                stderr.contains("AgentFS provider explicitly requested but not available")
                    || stderr.contains("AgentFS provider requested but not compiled")
                    || stderr.contains("permission denied")
                    || stderr.contains("Operation not permitted")
                    || stderr
                        .contains("Sandbox functionality is only available on Linux and macOS")
                    || stderr.contains("Failed to prepare AgentFS workspace"),
                "Unexpected failure: stdout={}, stderr={}",
                stdout,
                stderr
            );
            println!(
                "⚠️  AgentFS sandbox command failed as expected in test environment (missing provider/permissions)"
            );
        } else {
            println!("✅ AgentFS sandbox command executed successfully");
            // Verify the expected output from the echo command
            assert!(
                stdout.contains("agentfs test"),
                "Expected 'agentfs test' in output, got: {}",
                stdout
            );
        }

        // Test 2: Disable provider (should always work)
        let mut cmd_disable = Command::new(&binary_path);
        cmd_disable.args([
            "agent",
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "echo",
            "disable test",
        ]);

        let output_disable = cmd_disable
            .output()
            .expect("Failed to run ah agent sandbox with disable command");
        let stdout_disable = String::from_utf8_lossy(&output_disable.stdout);
        let stderr_disable = String::from_utf8_lossy(&output_disable.stderr);

        println!("Disable sandbox stdout: {}", stdout_disable);
        if !stderr_disable.is_empty() {
            println!("Disable sandbox stderr: {}", stderr_disable);
        }

        // Disable provider should work on both Linux and macOS
        if !output_disable.status.success() {
            assert!(
                stderr_disable
                    .contains("Sandbox functionality is only available on Linux and macOS"),
                "Disable provider should work on Linux/macOS: stdout={}, stderr={}",
                stdout_disable,
                stderr_disable
            );
            println!("⚠️  Sandbox disable test skipped (not on Linux/macOS)");
        } else {
            println!("✅ Disable provider sandbox executed successfully");
            // Verify the expected output from the echo command
            assert!(
                stdout_disable.contains("disable test"),
                "Expected 'disable test' in output, got: {}",
                stdout_disable
            );
        }

        println!("✅ AgentFS provider CLI integration test completed");
        println!("   This test verifies that:");
        println!("   1. `--fs-provider agentfs` flag is accepted");
        println!("   2. `--fs-provider disable` flag works");
        println!("   3. Provider selection logic routes correctly");
        println!(
            "   Note: Full AgentFS execution requires compiled agentfs feature and proper permissions"
        );
    }
}
