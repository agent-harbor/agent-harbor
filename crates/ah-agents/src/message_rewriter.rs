// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Message rewriter for ACP multi-tenant isolation and terminal interception.
//!
//! In access point mode, multiple clients may connect with overlapping IDs.
//! This component maintains mappings to ensure isolation and handles
//! terminal/create interception for sandbox execution.
//!
//! # ID Rewriting Types
//!
//! This component handles 4 types of ID rewriting:
//!
//! 1. **Request ID rewriting** (agent → client requests):
//!    - Prevents ID collisions when multiple sessions trigger similar requests
//!    - Maps original request ID to UUID for outbound requests from agent
//!    - Restores original ID in responses from client
//!
//! 2. **Session ID rewriting**:
//!    - Rewrites `params.sessionId` and `result.sessionId` to our generated ID
//!    - Used when agent uses its own sessionId instead of ours
//!
//! 3. **Terminal/create detection**:
//!    - Identifies terminal/create requests for interception
//!    - Extracts command parameters for sandbox execution
//!
//! 4. **Request-to-session mapping**:
//!    - Maps request ID to session ID for routing responses without sessionId
//!    - Used before sessionId is established in responses

use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

/// Rewrites ACP messages for multi-tenant isolation and terminal interception.
///
/// In access point mode, multiple clients may connect with overlapping IDs.
/// This component maintains mappings to ensure isolation and handles
/// terminal/create interception for sandbox execution.
pub struct MessageRewriter {
    /// Maps internal request UUID -> original request ID
    /// Used to restore original IDs in responses
    request_id_mappings: HashMap<String, Value>,

    /// Maps internal request UUID -> session ID (for response routing)
    /// Used when responses don't include sessionId
    request_to_session: HashMap<String, String>,

    /// Agent's original session ID (if different from ours)
    /// Used to detect when to rewrite sessionId in messages
    agent_session_id: Option<String>,

    /// Our generated session ID
    /// The sessionId we use for this session
    our_session_id: String,
}

/// Parameters extracted from a terminal/create request
#[derive(Debug, Clone)]
pub struct TerminalCreateParams {
    /// The command to execute
    pub command: String,

    /// Command arguments
    pub args: Vec<String>,

    /// Working directory (if specified)
    pub cwd: Option<PathBuf>,

    /// Environment variables
    pub env: Vec<(String, String)>,
}

impl MessageRewriter {
    /// Create a new message rewriter for a session.
    ///
    /// # Arguments
    ///
    /// * `our_session_id` - The session ID we generated for this session
    /// * `agent_session_id` - The agent's original session ID (if different from ours)
    pub fn new(our_session_id: String, agent_session_id: Option<String>) -> Self {
        Self {
            request_id_mappings: HashMap::new(),
            request_to_session: HashMap::new(),
            agent_session_id,
            our_session_id,
        }
    }

    /// Rewrite an outbound request from client to agent.
    ///
    /// This rewrites request IDs to prevent collisions when multiple clients
    /// send requests with the same ID to a shared agent process.
    ///
    /// # Arguments
    ///
    /// * `message` - The JSON-RPC message to rewrite (modified in place)
    ///
    /// # Returns
    ///
    /// The internal request UUID if the ID was rewritten, None otherwise.
    pub fn rewrite_client_request(&mut self, message: &mut Value) -> Option<String> {
        // Only rewrite requests (have "method" field)
        message.get("method")?;

        // Get the original request ID
        let original_id = message.get("id")?.clone();

        // Generate a UUID to prevent collisions
        let uuid = uuid::Uuid::new_v4().to_string();

        // Register the mapping
        self.request_id_mappings.insert(uuid.clone(), original_id);

        // Rewrite the ID in the message
        if let Some(obj) = message.as_object_mut() {
            obj.insert("id".to_string(), json!(uuid));
        }

        Some(uuid)
    }

    /// Rewrite an inbound message from agent to client.
    ///
    /// This handles:
    /// - Session ID rewriting (if agent uses its original sessionId)
    /// - Request ID rewriting for agent→client requests
    /// - Request ID restoration for agent→client responses
    ///
    /// # Arguments
    ///
    /// * `message` - The JSON-RPC message to rewrite (modified in place)
    ///
    /// # Returns
    ///
    /// `true` if the message was modified, `false` otherwise.
    pub fn rewrite_agent_message(&mut self, message: &mut Value) -> bool {
        let mut modified = false;

        // Rewrite sessionId if agent is using its original sessionId
        if let Some(ref agent_sid) = self.agent_session_id {
            // Check if message contains the agent's sessionId
            let has_agent_session_id = message
                .get("params")
                .and_then(|p| p.get("sessionId"))
                .and_then(|s| s.as_str())
                .map(|s| s == agent_sid)
                .unwrap_or(false)
                || message
                    .get("result")
                    .and_then(|r| r.get("sessionId"))
                    .and_then(|s| s.as_str())
                    .map(|s| s == agent_sid)
                    .unwrap_or(false);

            if has_agent_session_id {
                // Rewrite to our session ID
                if let Some(params) = message.get_mut("params").and_then(|p| p.as_object_mut()) {
                    params.insert("sessionId".to_string(), json!(&self.our_session_id));
                    modified = true;
                }
                if let Some(result) = message.get_mut("result").and_then(|r| r.as_object_mut()) {
                    result.insert("sessionId".to_string(), json!(&self.our_session_id));
                    modified = true;
                }
            }
        }

        // Handle request ID rewriting
        if message.get("method").is_some() {
            // This is a REQUEST from agent to client (e.g., permission request)
            // Rewrite the ID to prevent collisions when multiple sessions trigger similar requests
            if let Some(original_id) = message.get("id") {
                let uuid = self.register_request_id_internal(original_id.clone());
                if let Some(obj) = message.as_object_mut() {
                    obj.insert("id".to_string(), json!(uuid));
                    modified = true;
                }
            }
        } else if message.get("id").is_some() {
            // This is a RESPONSE from agent to client
            // Restore original request ID if this was a client request we rewrote
            if let Some(response_id) = message.get("id") {
                let original_id = self.try_restore_request_id(response_id);
                if original_id != *response_id {
                    // ID was a UUID that we generated, restore it
                    if let Some(obj) = message.as_object_mut() {
                        obj.insert("id".to_string(), original_id);
                        modified = true;
                    }
                }
            }
        }

        modified
    }

    /// Register a request ID mapping for agent→client requests (internal use).
    ///
    /// This is used internally by `rewrite_agent_message` to prevent ID collisions.
    fn register_request_id_internal(&mut self, original_id: Value) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        self.request_id_mappings.insert(uuid.clone(), original_id);
        uuid
    }

    /// Register a request ID mapping and return the internal UUID.
    ///
    /// This is used for client→agent requests to prevent ID collisions and
    /// enable response routing by request ID when sessionId is not available.
    ///
    /// # Arguments
    ///
    /// * `original_id` - The original request ID from the client
    /// * `session_id` - The session ID for request-to-session mapping
    ///
    /// # Returns
    ///
    /// The internal UUID to use for this request.
    pub fn register_request_id(&mut self, original_id: Value, session_id: &str) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        self.request_id_mappings.insert(uuid.clone(), original_id);
        self.request_to_session.insert(uuid.clone(), session_id.to_string());
        uuid
    }

    /// Try to restore original request ID from UUID.
    ///
    /// Returns the original ID if found, otherwise returns the input unchanged.
    ///
    /// # Arguments
    ///
    /// * `uuid_id` - The internal UUID to look up
    ///
    /// # Returns
    ///
    /// The original request ID if found, otherwise returns `uuid_id` unchanged.
    pub fn try_restore_request_id(&mut self, uuid_id: &Value) -> Value {
        if let Some(uuid_str) = uuid_id.as_str() {
            if let Some(original_id) = self.request_id_mappings.remove(uuid_str) {
                return original_id;
            }
        }
        uuid_id.clone()
    }

    /// Get the session ID for a request ID (for response routing).
    ///
    /// Returns and removes the session ID mapping for the given request ID.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The request ID to look up
    ///
    /// # Returns
    ///
    /// The session ID if found, None otherwise.
    pub fn take_request_session(&mut self, request_id: &str) -> Option<String> {
        self.request_to_session.remove(request_id)
    }

    /// Check if a message is a terminal/create request.
    ///
    /// # Arguments
    ///
    /// * `message` - The JSON-RPC message to check
    ///
    /// # Returns
    ///
    /// `true` if this is a terminal/create request, `false` otherwise.
    pub fn is_terminal_create(message: &Value) -> bool {
        message
            .get("method")
            .and_then(|m| m.as_str())
            .map(|method| method == "terminal/create")
            .unwrap_or(false)
    }

    /// Extract terminal/create parameters from a message.
    ///
    /// # Arguments
    ///
    /// * `message` - The JSON-RPC terminal/create message
    ///
    /// # Returns
    ///
    /// The extracted parameters if this is a valid terminal/create request, None otherwise.
    pub fn extract_terminal_create_params(message: &Value) -> Option<TerminalCreateParams> {
        if !Self::is_terminal_create(message) {
            return None;
        }

        let params = message.get("params")?;

        let command = params.get("command")?.as_str()?.to_string();

        let args = params
            .get("args")
            .and_then(|a| a.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();

        let cwd = params.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from);

        // ACP schema: `env` is an ARRAY of `EnvVariable` objects
        // `[{ "name": "K", "value": "V" }, ...]` (see acp-specs schema.json
        // `EnvVariable` and `CreateTerminalRequest.env`, and
        // vendor/agent-client-protocol-schema/rust/client.rs). It is NOT a
        // `{ "K": "V" }` object map; parsing it as an object silently dropped
        // every variable that real agents (claude-agent-acp, goose) send.
        let env = params
            .get("env")
            .and_then(|e| e.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let name = item.get("name").and_then(|n| n.as_str())?;
                        let value = item.get("value").and_then(|v| v.as_str()).unwrap_or("");
                        Some((name.to_string(), value.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();

        Some(TerminalCreateParams {
            command,
            args,
            cwd,
            env,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies MessageRewriter creation with session ID.
    #[test]
    #[serial_test::parallel(env)]
    fn test_new() {
        let rewriter = MessageRewriter::new("session-123".to_string(), None);
        assert_eq!(rewriter.our_session_id, "session-123");
        assert!(rewriter.agent_session_id.is_none());
        assert!(rewriter.request_id_mappings.is_empty());
        assert!(rewriter.request_to_session.is_empty());
    }

    /// Verifies MessageRewriter creation with both session IDs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_new_with_agent_session_id() {
        let rewriter = MessageRewriter::new(
            "session-123".to_string(),
            Some("agent-session-456".to_string()),
        );
        assert_eq!(rewriter.our_session_id, "session-123");
        assert_eq!(
            rewriter.agent_session_id.as_deref(),
            Some("agent-session-456")
        );
    }

    /// Verifies client request ID rewriting to UUID.
    #[test]
    #[serial_test::parallel(env)]
    fn test_rewrite_client_request() {
        let mut rewriter = MessageRewriter::new("session-123".to_string(), None);

        let mut request = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "test/method",
            "params": {}
        });

        let uuid = rewriter.rewrite_client_request(&mut request);
        assert!(uuid.is_some());

        let new_id = request.get("id").unwrap().as_str().unwrap();
        assert_ne!(new_id, "42");
        assert_eq!(new_id, uuid.unwrap());
    }

    /// Verifies response messages are not rewritten (no method).
    #[test]
    #[serial_test::parallel(env)]
    fn test_rewrite_client_request_no_method() {
        let mut rewriter = MessageRewriter::new("session-123".to_string(), None);

        let mut response = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "result": {}
        });

        let uuid = rewriter.rewrite_client_request(&mut response);
        assert!(uuid.is_none());
        assert_eq!(response.get("id").unwrap().as_i64().unwrap(), 42);
    }

    /// Verifies agent session ID replaced with our session ID.
    #[test]
    #[serial_test::parallel(env)]
    fn test_rewrite_agent_message_session_id() {
        let mut rewriter =
            MessageRewriter::new("our-session".to_string(), Some("agent-session".to_string()));

        let mut message = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "agent-session",
                "update": {}
            }
        });

        let modified = rewriter.rewrite_agent_message(&mut message);
        assert!(modified);
        assert_eq!(
            message.get("params").unwrap().get("sessionId").unwrap().as_str().unwrap(),
            "our-session"
        );
    }

    /// Verifies agent request ID rewritten and restorable.
    #[test]
    #[serial_test::parallel(env)]
    fn test_rewrite_agent_message_request_id() {
        let mut rewriter = MessageRewriter::new("session-123".to_string(), None);

        let mut request = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "session/request_permission",
            "params": {}
        });

        let original_id = request.get("id").unwrap().clone();
        let modified = rewriter.rewrite_agent_message(&mut request);
        assert!(modified);

        let new_id = request.get("id").unwrap().as_str().unwrap();
        assert_ne!(new_id, "42");

        // Should be able to restore
        let restored = rewriter.try_restore_request_id(&json!(new_id));
        assert_eq!(restored, original_id);
    }

    /// The agent's response to a client request whose id was rewritten gets
    /// the client's original id back and is reported as modified; a response
    /// whose id this rewriter never issued is left alone and reported
    /// unmodified ("Request ID restoration for agent→client responses").
    #[test]
    #[serial_test::parallel(env)]
    fn test_rewrite_agent_message_restores_client_request_id() {
        let mut rewriter = MessageRewriter::new("session-123".to_string(), None);

        let mut request = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "session/prompt",
            "params": {}
        });
        let uuid = rewriter
            .rewrite_client_request(&mut request)
            .expect("a client request gets an internal id");

        let mut response = json!({"jsonrpc": "2.0", "id": uuid, "result": {}});
        assert!(rewriter.rewrite_agent_message(&mut response));
        assert_eq!(response.get("id"), Some(&json!(42)));

        let mut foreign = json!({"jsonrpc": "2.0", "id": 7, "result": {}});
        assert!(!rewriter.rewrite_agent_message(&mut foreign));
        assert_eq!(foreign.get("id"), Some(&json!(7)));
    }

    /// Verifies request ID registration and single-use restoration.
    #[test]
    #[serial_test::parallel(env)]
    fn test_register_and_restore_request_id() {
        let mut rewriter = MessageRewriter::new("session-123".to_string(), None);

        let original_id = json!(42);
        let uuid = rewriter.register_request_id(original_id.clone(), "session-123");

        assert!(uuid::Uuid::parse_str(&uuid).is_ok());

        let restored = rewriter.try_restore_request_id(&json!(uuid.clone()));
        assert_eq!(restored, original_id);

        // Second restore should return the UUID (mapping consumed)
        let not_found = rewriter.try_restore_request_id(&json!(uuid));
        assert_eq!(not_found, json!(uuid));
    }

    /// Verifies request-to-session mapping retrieval and removal.
    #[test]
    #[serial_test::parallel(env)]
    fn test_take_request_session() {
        let mut rewriter = MessageRewriter::new("session-123".to_string(), None);

        let uuid = rewriter.register_request_id(json!(42), "session-abc");
        assert_eq!(
            rewriter.take_request_session(&uuid),
            Some("session-abc".to_string())
        );
        assert_eq!(rewriter.take_request_session(&uuid), None);
    }

    /// Verifies terminal/create method detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_is_terminal_create() {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "terminal/create",
            "params": {
                "command": "ls",
                "args": ["-la"]
            }
        });

        assert!(MessageRewriter::is_terminal_create(&message));

        let not_terminal = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {}
        });

        assert!(!MessageRewriter::is_terminal_create(&not_terminal));
    }

    /// Verifies terminal/create param extraction with all fields.
    /// Verifies terminal/create param extraction using the ACP-schema `env`
    /// wire form: an ARRAY of `{ name, value }` objects (`EnvVariable[]`), which
    /// is what claude-agent-acp and goose actually send. See acp-specs
    /// schema.json `EnvVariable` / `CreateTerminalRequest.env` and
    /// vendor/agent-client-protocol-schema/rust/client.rs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_terminal_create_params() {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "terminal/create",
            "params": {
                "command": "ls",
                "args": ["-la", "/tmp"],
                "cwd": "/home/user",
                "env": [
                    { "name": "PATH", "value": "/usr/bin" },
                    { "name": "HOME", "value": "/home/user" }
                ]
            }
        });

        let params = MessageRewriter::extract_terminal_create_params(&message).unwrap();
        assert_eq!(params.command, "ls");
        assert_eq!(params.args, vec!["-la", "/tmp"]);
        assert_eq!(params.cwd, Some(PathBuf::from("/home/user")));
        // The array form must be parsed into ordered (name, value) pairs.
        assert_eq!(
            params.env,
            vec![
                ("PATH".to_string(), "/usr/bin".to_string()),
                ("HOME".to_string(), "/home/user".to_string()),
            ]
        );
    }

    /// Regression guard: the legacy `{ "K": "V" }` OBJECT form for `env` is NOT
    /// the ACP schema and must NOT silently "work". After the fix it parses to
    /// an empty env (rather than swallowing the wrong shape as valid vars).
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_terminal_create_params_object_env_is_not_schema() {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "terminal/create",
            "params": {
                "command": "ls",
                "env": {
                    "PATH": "/usr/bin",
                    "HOME": "/home/user"
                }
            }
        });

        let params = MessageRewriter::extract_terminal_create_params(&message).unwrap();
        assert!(
            params.env.is_empty(),
            "the non-schema object env form must not parse as populated vars"
        );
    }

    /// Verifies terminal/create param extraction with minimal fields.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_terminal_create_params_minimal() {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "terminal/create",
            "params": {
                "command": "pwd"
            }
        });

        let params = MessageRewriter::extract_terminal_create_params(&message).unwrap();
        assert_eq!(params.command, "pwd");
        assert!(params.args.is_empty());
        assert!(params.cwd.is_none());
        assert!(params.env.is_empty());
    }

    /// Verifies None returned for non-terminal/create messages.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_terminal_create_params_invalid() {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {}
        });

        assert!(MessageRewriter::extract_terminal_create_params(&message).is_none());
    }
}
