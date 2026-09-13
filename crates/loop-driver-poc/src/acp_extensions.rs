// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Extension Methods for Agent Harbor
//!
//! This module implements client-side support for Harbor-specific ACP extensions
//! as defined in `specs/ACP.extensions.md`. These extensions enable:
//! - Filesystem snapshots and branching
//! - Multi-agent session creation
//! - Workspace introspection
//! - Pipeline monitoring
//!
//! # Extension Capability Detection
//!
//! Extensions are advertised via the `_meta.agent.harbor` field in the
//! `initialize` response. Clients should check for capabilities before
//! calling extension methods.
//!
//! # Example Usage
//!
//! ```rust,ignore
//! let client = AcpExtensionClient::new(session);
//!
//! if client.has_harbor_extensions() {
//!     // Create a snapshot
//!     let snapshot = client.snapshot_create("before-tests").await?;
//!
//!     // Branch from snapshot
//!     let (branch, sessions) = client.branch_create(
//!         &snapshot.id,
//!         "fix-tests",
//!         "Fix failing tests",
//!     ).await?;
//! }
//! ```

use ah_agents::acp_session::AcpAgentSession;
use ah_domain_types::AgentActivitySource;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, warn};

/// Harbor ACP extension capabilities.
///
/// This structure represents the capabilities advertised by the ACP server
/// in the `_meta.agent.harbor` field of the `initialize` response.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarborCapabilities {
    /// Snapshot and time-travel capabilities
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<SnapshotCapabilities>,

    /// Workspace introspection capabilities
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceCapabilities>,

    /// Pipeline introspection capabilities
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline_introspection: Option<PipelineCapabilities>,
}

/// Snapshot and branching capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotCapabilities {
    /// Capability version
    pub version: u32,

    /// Whether timeline seek is supported
    pub supports_timeline_seek: bool,

    /// Whether branching is supported
    pub supports_branching: bool,

    /// Whether follow playback is supported
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_follow_playback: Option<bool>,
}

/// Workspace introspection capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCapabilities {
    /// Capability version
    pub version: u32,

    /// Whether workspace diffs are supported
    pub supports_diffs: bool,
}

/// Pipeline introspection capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineCapabilities {
    /// Capability version
    pub version: u32,

    /// Whether step streaming is supported
    pub supports_step_streaming: bool,
}

/// Snapshot metadata from `_ah/snapshot_create`.
///
/// Represents a filesystem snapshot that can be branched or used for
/// time-travel debugging.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Unique snapshot identifier
    pub id: String,

    /// Optional human-readable label
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,

    /// Snapshot provider (zfs, btrfs, agentharborfs, git)
    pub provider: String,

    /// Working copy mode (cow-overlay, worktree, in-place)
    pub working_copy: String,

    /// Execution path within the snapshot
    pub exec_path: String,

    /// Creation timestamp (ISO 8601)
    pub created_at: String,

    /// Whether this snapshot can be branched
    pub branchable: bool,

    /// Opaque cleanup token
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup_token: Option<String>,

    /// Anchor point in the execution timeline
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<SnapshotAnchor>,
}

/// Anchor point in the execution timeline for a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotAnchor {
    /// Execution ID from the recorder
    pub execution_id: String,

    /// Byte offset in the recording
    pub byte_offset: u64,

    /// Timeline timestamp (seconds since session start)
    pub timeline_ts: f64,
}

/// Branch metadata from `_ah/branch_create`.
///
/// Represents a branched workspace created from a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Branch {
    /// Unique branch identifier
    pub branch_id: String,

    /// Human-readable branch name
    pub name: String,

    /// Source snapshot ID
    pub snapshot_id: String,

    /// Mount path for the branch workspace
    pub mount_path: String,

    /// Branch status (running, paused, completed, etc.)
    pub status: String,

    /// Parent session ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,

    /// Creator identifier
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

/// Configuration for creating a new agent session.
///
/// Used with `_ah/session/new` to spawn multiple agent instances.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // Reserved for future M6+ implementation
pub struct AgentConfig {
    /// Model configuration
    pub model: ModelConfig,

    /// Number of identical sessions to spawn (default: 1)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,

    /// Delivery configuration for results
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryConfig>,

    /// Agent-specific start options
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_start_options: Option<AgentStartOptions>,
}

/// Model configuration for agent sessions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // Reserved for future M6+ implementation
pub struct ModelConfig {
    /// Model identifier (e.g., "claude-3-5-sonnet-20241022")
    pub id: String,

    /// Provider name (e.g., "anthropic", "openai")
    pub provider: String,

    /// Provider-specific model settings
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
}

/// Delivery configuration for agent results.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // Reserved for future M6+ implementation
pub struct DeliveryConfig {
    /// Delivery mode (pr, commit, patch, etc.)
    pub mode: String,

    /// Target branch for PR delivery
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
}

/// Agent start options passed through to `ah agent start`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // Reserved for future M6+ implementation
pub struct AgentStartOptions {
    /// Path to agent configuration file
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,

    /// Working copy mode override
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_copy: Option<String>,

    /// Sandbox flags
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox_flags: Option<Vec<String>>,
}

/// Session metadata returned from `_ah/session/new`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // Reserved for future M6+ implementation
pub struct SessionInfo {
    /// Unique session identifier
    pub session_id: String,

    /// Model configuration used
    pub model: ModelConfig,

    /// Agent configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_config: Option<Value>,

    /// Metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub _meta: Option<Value>,
}

/// ACP Extension Client.
///
/// Provides methods for calling Harbor-specific ACP extensions.
/// All methods check capabilities before making requests and return
/// appropriate errors if extensions are unavailable.
pub struct AcpExtensionClient {
    /// Underlying ACP session
    session: Arc<Mutex<AcpAgentSession>>,

    /// Detected Harbor capabilities (None if not advertised)
    capabilities: Option<HarborCapabilities>,

    /// Request ID counter for JSON-RPC requests
    next_request_id: Arc<Mutex<u64>>,
}

impl AcpExtensionClient {
    /// Create a new ACP extension client.
    ///
    /// # Arguments
    ///
    /// * `session` - Active ACP agent session
    ///
    /// # Returns
    ///
    /// A new extension client with no capabilities detected yet.
    /// Call `detect_capabilities()` after initialization to parse capabilities.
    #[allow(dead_code)] // Reserved for future M6+ implementation
    pub fn new(session: AcpAgentSession) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
            capabilities: None,
            next_request_id: Arc::new(Mutex::new(100)), // Start at 100 to avoid conflicts
        }
    }

    /// Detect Harbor extension capabilities from initialize response.
    ///
    /// This should be called after the ACP session initialization completes.
    /// The capabilities are parsed from the `_meta.agent.harbor` field.
    ///
    /// # Arguments
    ///
    /// * `initialize_response` - The parsed JSON response from `initialize`
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let init_response = /* get from initialize */;
    /// client.detect_capabilities(&init_response);
    /// ```
    #[allow(dead_code)] // Reserved for future M6+ implementation
    pub fn detect_capabilities(&mut self, initialize_response: &Value) {
        // Look for _meta.agent.harbor in the response
        let harbor_caps = initialize_response
            .get("result")
            .or_else(|| initialize_response.get("agentCapabilities"))
            .and_then(|result| result.get("_meta"))
            .and_then(|meta| meta.get("agent.harbor"));

        if let Some(caps) = harbor_caps {
            match serde_json::from_value::<HarborCapabilities>(caps.clone()) {
                Ok(parsed_caps) => {
                    debug!(?parsed_caps, "Detected Harbor extension capabilities");
                    self.capabilities = Some(parsed_caps);
                }
                Err(e) => {
                    warn!(error = %e, "Failed to parse Harbor capabilities");
                    self.capabilities = None;
                }
            }
        } else {
            debug!("No Harbor extensions detected in initialize response");
            self.capabilities = None;
        }
    }

    /// Check if Harbor extensions are supported.
    ///
    /// # Returns
    ///
    /// `true` if any Harbor capabilities were detected, `false` otherwise.
    pub fn has_harbor_extensions(&self) -> bool {
        self.capabilities.is_some()
    }

    /// Get the detected capabilities.
    ///
    /// # Returns
    ///
    /// The Harbor capabilities if detected, None otherwise.
    pub fn capabilities(&self) -> Option<&HarborCapabilities> {
        self.capabilities.as_ref()
    }

    /// Check if snapshot capabilities are available.
    pub fn has_snapshot_support(&self) -> bool {
        self.capabilities.as_ref().and_then(|c| c.snapshots.as_ref()).is_some()
    }

    /// Check if workspace capabilities are available.
    #[allow(dead_code)] // Reserved for future M6+ implementation
    pub fn has_workspace_support(&self) -> bool {
        self.capabilities.as_ref().and_then(|c| c.workspace.as_ref()).is_some()
    }

    /// Get the next request ID for JSON-RPC.
    async fn next_id(&self) -> u64 {
        let mut id = self.next_request_id.lock().await;
        let current = *id;
        *id += 1;
        current
    }

    /// Send a JSON-RPC request and wait for response.
    ///
    /// This is an internal helper that handles the request/response flow.
    /// Note: This is a simplified implementation that doesn't actually wait
    /// for responses yet. A full implementation would need to:
    /// 1. Send the request
    /// 2. Poll events until we get a response with matching ID
    /// 3. Parse and return the result
    ///
    /// For now, we just send the request and return an error indicating
    /// that response handling is not yet implemented.
    async fn send_request(&self, method: &str, params: Value) -> Result<Value> {
        let request_id = self.next_id().await;

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": params,
        });

        let session = self.session.lock().await;

        // Note: AcpAgentSession::send_to_agent is private, so we can't call it directly.
        // In a real implementation, we would need to either:
        // 1. Add a public method to AcpAgentSession for sending custom JSON-RPC
        // 2. Expose the send_to_agent method
        // 3. Use the session's poll_event mechanism to send responses
        //
        // For this PoC, we'll document this limitation and return an error.

        debug!(
            method = %method,
            request_id = request_id,
            "Would send ACP extension request: {}",
            request.to_string()
        );

        drop(session);

        // TODO: Actual request/response handling requires extending AcpAgentSession
        // to expose a send_custom_request() method or making send_to_agent public.
        anyhow::bail!(
            "ACP extension request/response not yet implemented - requires AcpAgentSession API extension"
        )
    }

    /// Create a snapshot of the current workspace.
    ///
    /// Calls the `_ah/snapshot_create` extension method.
    ///
    /// # Arguments
    ///
    /// * `label` - Human-readable label for the snapshot
    ///
    /// # Returns
    ///
    /// Snapshot metadata on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Snapshot capabilities are not available
    /// - The request fails
    /// - The response cannot be parsed
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let snapshot = client.snapshot_create("before-tests").await?;
    /// println!("Created snapshot: {}", snapshot.id);
    /// ```
    pub async fn snapshot_create(&self, label: &str) -> Result<Snapshot> {
        if !self.has_snapshot_support() {
            anyhow::bail!(
                "Snapshot capabilities not available - server does not support Harbor extensions"
            );
        }

        let session = self.session.lock().await;
        let session_id = session.session_id();

        let params = serde_json::json!({
            "sessionId": session_id,
            "label": label,
        });

        drop(session);

        let response = self
            .send_request("_ah/snapshot_create", params)
            .await
            .context("Failed to create snapshot")?;

        let snapshot = response
            .get("snapshot")
            .ok_or_else(|| anyhow::anyhow!("Missing 'snapshot' field in response"))?;

        serde_json::from_value(snapshot.clone()).context("Failed to parse snapshot metadata")
    }

    /// Create a branch from a snapshot.
    ///
    /// Calls the `_ah/branch_create` extension method. This creates a new
    /// branched workspace and launches agent session(s) in that workspace.
    ///
    /// # Arguments
    ///
    /// * `snapshot_id` - ID of the snapshot to branch from
    /// * `name` - Human-readable branch name
    /// * `prompt` - Initial prompt for the branched session(s)
    ///
    /// # Returns
    ///
    /// A tuple of (branch metadata, list of session IDs) on success.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Snapshot capabilities are not available
    /// - The request fails
    /// - The response cannot be parsed
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let (branch, sessions) = client.branch_create(
    ///     "snap-123",
    ///     "fix-tests",
    ///     "Fix the failing unit tests",
    /// ).await?;
    /// println!("Created branch {} with {} sessions", branch.branch_id, sessions.len());
    /// ```
    pub async fn branch_create(
        &self,
        snapshot_id: &str,
        name: &str,
        prompt: &str,
    ) -> Result<(Branch, Vec<String>)> {
        if !self.has_snapshot_support() {
            anyhow::bail!(
                "Snapshot capabilities not available - server does not support Harbor extensions"
            );
        }

        let session = self.session.lock().await;
        let session_id = session.session_id();

        let params = serde_json::json!({
            "sessionId": session_id,
            "from": {
                "snapshotId": snapshot_id,
            },
            "branch": {
                "name": name,
            },
            "prompt": prompt,
        });

        drop(session);

        let response = self
            .send_request("_ah/branch_create", params)
            .await
            .context("Failed to create branch")?;

        let branch = response
            .get("branch")
            .ok_or_else(|| anyhow::anyhow!("Missing 'branch' field in response"))?;

        let branch_meta: Branch =
            serde_json::from_value(branch.clone()).context("Failed to parse branch metadata")?;

        let new_sessions = response
            .get("newSessions")
            .and_then(|s| s.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        Ok((branch_meta, new_sessions))
    }

    /// Create multiple agent sessions at once.
    ///
    /// Calls the `_ah/session/new` extension method. This is Harbor's
    /// multi-agent analogue of the standard ACP `session/new` method.
    ///
    /// # Arguments
    ///
    /// * `agents` - List of agent configurations to spawn
    ///
    /// # Returns
    ///
    /// A list of session IDs for the created sessions.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Harbor extensions are not available
    /// - The request fails
    /// - The response cannot be parsed
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let agents = vec![
    ///     AgentConfig {
    ///         model: ModelConfig {
    ///             id: "claude-3-5-sonnet-20241022".to_string(),
    ///             provider: "anthropic".to_string(),
    ///             settings: None,
    ///         },
    ///         count: Some(2),
    ///         delivery: None,
    ///         agent_start_options: None,
    ///     },
    /// ];
    ///
    /// let session_ids = client.session_new(agents).await?;
    /// println!("Created {} sessions", session_ids.len());
    /// ```
    #[allow(dead_code)] // Reserved for future M6+ implementation
    pub async fn session_new(&self, agents: Vec<AgentConfig>) -> Result<Vec<String>> {
        if !self.has_harbor_extensions() {
            anyhow::bail!(
                "Harbor extensions not available - server does not support multi-agent session creation"
            );
        }

        let params = serde_json::json!({
            "agents": agents,
        });

        let response = self
            .send_request("_ah/session/new", params)
            .await
            .context("Failed to create sessions")?;

        let sessions = response
            .get("sessions")
            .and_then(|s| s.as_array())
            .ok_or_else(|| anyhow::anyhow!("Missing 'sessions' field in response"))?;

        let session_ids: Vec<String> = sessions
            .iter()
            .filter_map(|s| s.get("sessionId").and_then(|id| id.as_str()))
            .map(|s| s.to_string())
            .collect();

        if session_ids.is_empty() {
            anyhow::bail!("No session IDs returned from _ah/session/new");
        }

        Ok(session_ids)
    }

    /// Get information about the workspace.
    ///
    /// Calls the `_ah/workspace/info` extension method.
    ///
    /// # Returns
    ///
    /// Workspace metadata on success.
    ///
    /// # Errors
    ///
    /// Returns an error if workspace capabilities are not available or the request fails.
    #[allow(dead_code)] // Reserved for future M6+ implementation
    pub async fn workspace_info(&self) -> Result<Value> {
        if !self.has_workspace_support() {
            anyhow::bail!("Workspace capabilities not available");
        }

        let session = self.session.lock().await;
        let session_id = session.session_id();

        let params = serde_json::json!({
            "sessionId": session_id,
        });

        drop(session);

        self.send_request("_ah/workspace/info", params)
            .await
            .context("Failed to get workspace info")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies full HarborCapabilities parsing from ACP init response with all features.
    #[test]
    fn test_capability_detection_full() {
        let init_response = serde_json::json!({
            "result": {
                "agentCapabilities": {
                    "loadSession": true,
                    "_meta": {
                        "agent.harbor": {
                            "snapshots": {
                                "version": 1,
                                "supportsTimelineSeek": true,
                                "supportsBranching": true,
                                "supportsFollowPlayback": true
                            },
                            "workspace": {
                                "version": 1,
                                "supportsDiffs": true
                            },
                            "pipelineIntrospection": {
                                "version": 1,
                                "supportsStepStreaming": true
                            }
                        }
                    }
                }
            }
        });

        // Note: We can't actually create an AcpExtensionClient in tests without
        // a real AcpAgentSession, so we'll just test the serde roundtrip
        let caps_value =
            init_response["result"]["agentCapabilities"]["_meta"]["agent.harbor"].clone();
        let caps: HarborCapabilities = serde_json::from_value(caps_value).unwrap();

        assert!(caps.snapshots.is_some());
        assert!(caps.workspace.is_some());
        assert!(caps.pipeline_introspection.is_some());

        let snap_caps = caps.snapshots.unwrap();
        assert_eq!(snap_caps.version, 1);
        assert!(snap_caps.supports_timeline_seek);
        assert!(snap_caps.supports_branching);
    }

    /// Verifies HarborCapabilities parsing with minimal/partial features enabled.
    #[test]
    fn test_capability_detection_minimal() {
        let init_response = serde_json::json!({
            "result": {
                "agentCapabilities": {
                    "loadSession": true,
                    "_meta": {
                        "agent.harbor": {
                            "snapshots": {
                                "version": 1,
                                "supportsTimelineSeek": false,
                                "supportsBranching": true
                            }
                        }
                    }
                }
            }
        });

        let caps_value =
            init_response["result"]["agentCapabilities"]["_meta"]["agent.harbor"].clone();
        let caps: HarborCapabilities = serde_json::from_value(caps_value).unwrap();

        assert!(caps.snapshots.is_some());
        assert!(caps.workspace.is_none());

        let snap_caps = caps.snapshots.unwrap();
        assert_eq!(snap_caps.version, 1);
        assert!(!snap_caps.supports_timeline_seek);
        assert!(snap_caps.supports_branching);
    }

    /// Verifies Snapshot struct deserialization including anchor metadata.
    #[test]
    fn test_snapshot_metadata_parsing() {
        let snapshot_json = serde_json::json!({
            "id": "snap-01HV123",
            "label": "before-tests",
            "provider": "zfs",
            "workingCopy": "cow-overlay",
            "execPath": "/workspace",
            "createdAt": "2025-02-01T12:34:56.123Z",
            "branchable": true,
            "cleanupToken": "opaque-token",
            "anchor": {
                "executionId": "exec-01HV456",
                "byteOffset": 198000,
                "timelineTs": 123.45
            }
        });

        let snapshot: Snapshot = serde_json::from_value(snapshot_json).unwrap();
        assert_eq!(snapshot.id, "snap-01HV123");
        assert_eq!(snapshot.label, Some("before-tests".to_string()));
        assert_eq!(snapshot.provider, "zfs");
        assert!(snapshot.branchable);
        assert!(snapshot.anchor.is_some());

        let anchor = snapshot.anchor.unwrap();
        assert_eq!(anchor.execution_id, "exec-01HV456");
        assert_eq!(anchor.byte_offset, 198000);
        assert_eq!(anchor.timeline_ts, 123.45);
    }

    /// Verifies Branch struct deserialization from JSON.
    #[test]
    fn test_branch_metadata_parsing() {
        let branch_json = serde_json::json!({
            "branchId": "branch-01HV789",
            "name": "fix-tests",
            "snapshotId": "snap-01HV123",
            "mountPath": "/var/lib/ah/branches/branch-01HV789",
            "status": "running",
            "parentSessionId": "sess-01HV456",
            "createdBy": "user-123"
        });

        let branch: Branch = serde_json::from_value(branch_json).unwrap();
        assert_eq!(branch.branch_id, "branch-01HV789");
        assert_eq!(branch.name, "fix-tests");
        assert_eq!(branch.snapshot_id, "snap-01HV123");
        assert_eq!(branch.status, "running");
    }

    /// Verifies AgentConfig serialization with model, delivery, and start options.
    #[test]
    fn test_agent_config_serialization() {
        let config = AgentConfig {
            model: ModelConfig {
                id: "claude-3-5-sonnet-20241022".to_string(),
                provider: "anthropic".to_string(),
                settings: Some(serde_json::json!({"maxTokens": 8000})),
            },
            count: Some(2),
            delivery: Some(DeliveryConfig {
                mode: "pr".to_string(),
                target_branch: Some("main".to_string()),
            }),
            agent_start_options: Some(AgentStartOptions {
                config_path: Some("/etc/ah/claude.toml".to_string()),
                working_copy: Some("cow-overlay".to_string()),
                sandbox_flags: Some(vec!["network=isolated".to_string()]),
            }),
        };

        let json = serde_json::to_value(&config).unwrap();
        assert!(json.get("model").is_some());
        assert_eq!(json["count"], 2);
        assert!(json.get("delivery").is_some());

        // Round-trip test
        let parsed: AgentConfig = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.model.id, "claude-3-5-sonnet-20241022");
        assert_eq!(parsed.count, Some(2));
    }
}
