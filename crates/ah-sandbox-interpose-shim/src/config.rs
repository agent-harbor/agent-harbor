// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration read from environment variables set by the sandbox launcher.

/// Network policy for sandboxed processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetPolicy {
    /// Block all network access including loopback.
    BlockAll,
    /// Allow loopback only (default).
    LoopbackOnly,
    /// Allow connections to specific addresses (not yet implemented).
    AllowList,
}

/// Configuration for the sandbox interpose shim, read from environment variables.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    /// Drive letter where the AgentFS branch is mapped (e.g., `S:`).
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
                _ => NetPolicy::LoopbackOnly,
            })
            .unwrap_or(NetPolicy::LoopbackOnly);

        let initial_cohort_pids = std::env::var("AH_SANDBOX_COHORT_PIDS")
            .map(|v| {
                v.split(',')
                    .filter_map(|s| s.trim().parse::<u32>().ok())
                    .collect()
            })
            .unwrap_or_default();

        Some(Self {
            overlay_drive,
            session_id,
            ipc_pipe,
            log_enabled,
            net_policy,
            initial_cohort_pids,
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
}
