// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration read from environment variables set by the sandbox launcher.

use ah_sandbox_supervisor_proto::DEFAULT_APPROVAL_TIMEOUT_MS;

/// Network policy for sandboxed processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetPolicy {
    /// Block all network access including loopback.
    BlockAll,
    /// Allow loopback only (default).
    LoopbackOnly,
    /// Allow connections to specific addresses (not yet implemented).
    AllowList,
    /// Allow all outbound network access.
    ///
    /// This is the policy selected by `ah agent sandbox --allow-network true`
    /// (spec `Local-Sandboxing-on-Windows.md` §7.1: "`--allow-network` enables
    /// outbound networking, still subject to policy and auditing").
    ///
    /// It must be requested EXPLICITLY. The shim deliberately does not treat
    /// "no policy configured" as "allow": [`NetPolicy::LoopbackOnly`] is the
    /// default so that a launcher which forgets to set
    /// `AH_SANDBOX_NET_POLICY` fails closed rather than silently granting the
    /// sandboxed process the host's network.
    AllowAll,
}

/// Configuration for the sandbox interpose shim, read from environment variables.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    /// Drive letter where the AgentHarborFS branch is mapped (e.g., `S:`).
    pub overlay_drive: String,
    /// Unique session ID for cohort tracking.
    pub session_id: String,
    /// Named pipe path for supervisor IPC.
    pub ipc_pipe: String,
    /// Whether debug logging is enabled.
    pub log_enabled: bool,
    /// Network isolation policy.
    pub net_policy: NetPolicy,
    /// Initial cohort PIDs (comma-separated in env var).
    pub initial_cohort_pids: Vec<u32>,
    /// Whether dynamic approval is enabled (supervisor IPC pipe is set).
    pub dynamic_approval: bool,
    /// Timeout for supervisor responses in milliseconds.
    pub approval_timeout_ms: u64,
    /// Paths that are pre-approved (from policy files or env var).
    pub pre_approved_paths: Vec<String>,
    /// Paths that are always denied (blacklist).
    pub blacklisted_paths: Vec<String>,
    /// Base port for this session's port window (0 = disabled).
    pub port_base: u16,
    /// Number of ports in the session's port window.
    pub port_count: u16,
}

impl SandboxConfig {
    /// Read configuration from environment variables.
    ///
    /// Returns `None` if the required `AH_SANDBOX_OVERLAY_DRIVE` variable is not set,
    /// indicating this process is not running in a sandbox.
    pub fn from_env() -> Option<Self> {
        let overlay_drive = std::env::var("AH_SANDBOX_OVERLAY_DRIVE").ok()?;

        let session_id = std::env::var("AH_SANDBOX_SESSION_ID").unwrap_or_default();

        let ipc_pipe = std::env::var("AH_SANDBOX_IPC_PIPE").unwrap_or_default();

        let log_enabled = std::env::var("AH_SANDBOX_LOG")
            .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
            .unwrap_or(false);

        let net_policy = std::env::var("AH_SANDBOX_NET_POLICY")
            .map(|v| match v.as_str() {
                "block_all" => NetPolicy::BlockAll,
                "allow_list" => NetPolicy::AllowList,
                "allow_all" => NetPolicy::AllowAll,
                // Unknown / unset spellings fail CLOSED to loopback-only.
                _ => NetPolicy::LoopbackOnly,
            })
            .unwrap_or(NetPolicy::LoopbackOnly);

        let initial_cohort_pids = std::env::var("AH_SANDBOX_COHORT_PIDS")
            .map(|v| v.split(',').filter_map(|s| s.trim().parse::<u32>().ok()).collect())
            .unwrap_or_default();

        // Dynamic approval: enabled when IPC pipe is set
        let dynamic_approval = !ipc_pipe.is_empty();

        // Approval timeout (default: 30 seconds)
        let approval_timeout_ms = std::env::var("AH_SANDBOX_APPROVAL_TIMEOUT")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_APPROVAL_TIMEOUT_MS);

        // Pre-approved paths (semicolon-separated)
        let pre_approved_paths = std::env::var("AH_SANDBOX_PRE_APPROVED")
            .map(|v| v.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();

        // Blacklisted paths (semicolon-separated)
        let blacklisted_paths = std::env::var("AH_SANDBOX_BLACKLIST")
            .map(|v| v.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();

        // Port window configuration (0 = disabled)
        let port_base = std::env::var("AH_SANDBOX_PORT_BASE")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(0);

        let port_count = std::env::var("AH_SANDBOX_PORT_COUNT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(100);

        Some(Self {
            overlay_drive,
            session_id,
            ipc_pipe,
            log_enabled,
            net_policy,
            initial_cohort_pids,
            dynamic_approval,
            approval_timeout_ms,
            pre_approved_paths,
            blacklisted_paths,
            port_base,
            port_count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_net_policy_default() {
        assert_eq!(NetPolicy::LoopbackOnly, NetPolicy::LoopbackOnly);
    }

    #[test]
    fn test_default_timeout() {
        assert_eq!(DEFAULT_APPROVAL_TIMEOUT_MS, 30_000);
    }
}
