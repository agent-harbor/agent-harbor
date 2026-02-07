// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed ACP message parsing layer.

use agent_client_protocol::{
    CreateTerminalRequest, Error as AcpError, InitializeResponse, KillTerminalCommandRequest,
    NewSessionResponse, PromptResponse, ReadTextFileRequest, ReleaseTerminalRequest,
    RequestPermissionRequest, SessionNotification, TerminalOutputRequest,
    WaitForTerminalExitRequest, WriteTextFileRequest,
};
use serde_json::Value;
use std::fmt;

const SESSION_UPDATE_METHOD: &str = "session/update";
const TERMINAL_CREATE_METHOD: &str = "terminal/create";
const TERMINAL_OUTPUT_METHOD: &str = "terminal/output";
const TERMINAL_RELEASE_METHOD: &str = "terminal/release";
const TERMINAL_KILL_METHOD: &str = "terminal/kill";
const TERMINAL_WAIT_FOR_EXIT_METHOD: &str = "terminal/waitForExit";
const REQUEST_PERMISSION_METHOD: &str = "session/request_permission";
const FS_READ_TEXT_FILE_METHOD: &str = "fs/readTextFile";
const FS_WRITE_TEXT_FILE_METHOD: &str = "fs/writeTextFile";

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum AcpMessage {
    SessionUpdate(SessionNotification),
    TerminalCreate {
        id: Value,
        request: CreateTerminalRequest,
    },
    TerminalOutput {
        id: Value,
        request: TerminalOutputRequest,
    },
    TerminalRelease {
        id: Value,
        request: ReleaseTerminalRequest,
    },
    TerminalKill {
        id: Value,
        request: KillTerminalCommandRequest,
    },
    TerminalWaitForExit {
        id: Value,
        request: WaitForTerminalExitRequest,
    },
    RequestPermission {
        id: Value,
        request: RequestPermissionRequest,
    },
    ReadTextFile {
        id: Value,
        request: ReadTextFileRequest,
    },
    WriteTextFile {
        id: Value,
        request: WriteTextFileRequest,
    },
    InitializeResponse {
        id: Value,
        response: InitializeResponse,
    },
    NewSessionResponse {
        id: Value,
        response: NewSessionResponse,
    },
    PromptResponse {
        id: Value,
        response: PromptResponse,
    },
    ErrorResponse {
        id: Value,
        error: AcpError,
    },
    ExtNotification {
        method: String,
        params: Value,
    },
    ExtRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Unknown {
        raw: Value,
    },
}

impl AcpMessage {
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::SessionUpdate(notif) => Some(notif.session_id.0.as_ref()),
            Self::TerminalCreate { request, .. } => Some(request.session_id.0.as_ref()),
            Self::TerminalOutput { request, .. } => Some(request.session_id.0.as_ref()),
            Self::TerminalRelease { request, .. } => Some(request.session_id.0.as_ref()),
            Self::TerminalKill { request, .. } => Some(request.session_id.0.as_ref()),
            Self::TerminalWaitForExit { request, .. } => Some(request.session_id.0.as_ref()),
            Self::RequestPermission { request, .. } => Some(request.session_id.0.as_ref()),
            Self::ReadTextFile { request, .. } => Some(request.session_id.0.as_ref()),
            Self::WriteTextFile { request, .. } => Some(request.session_id.0.as_ref()),
            Self::NewSessionResponse { response, .. } => Some(response.session_id.0.as_ref()),
            _ => None,
        }
    }

    pub fn is_terminal_create(&self) -> bool {
        matches!(self, Self::TerminalCreate { .. })
    }

    pub fn request_id(&self) -> Option<&Value> {
        match self {
            Self::TerminalCreate { id, .. }
            | Self::TerminalOutput { id, .. }
            | Self::TerminalRelease { id, .. }
            | Self::TerminalKill { id, .. }
            | Self::TerminalWaitForExit { id, .. }
            | Self::RequestPermission { id, .. }
            | Self::ReadTextFile { id, .. }
            | Self::WriteTextFile { id, .. }
            | Self::InitializeResponse { id, .. }
            | Self::NewSessionResponse { id, .. }
            | Self::PromptResponse { id, .. }
            | Self::ErrorResponse { id, .. }
            | Self::ExtRequest { id, .. } => Some(id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AcpParseError {
    pub method: Option<String>,
    pub context: String,
    pub message: String,
}

impl AcpParseError {
    pub fn new(
        method: Option<String>,
        context: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            method,
            context: context.into(),
            message: message.into(),
        }
    }

    pub fn missing_field(method: Option<String>, field: impl Into<String>) -> Self {
        let field = field.into();
        Self::new(
            method,
            format!("missing field: {}", field),
            format!("Required field '{}' not found", field),
        )
    }

    pub fn invalid_structure(method: Option<String>, context: impl Into<String>) -> Self {
        let ctx = context.into();
        Self::new(
            method,
            ctx.clone(),
            format!("Invalid message structure: {}", ctx),
        )
    }

    pub fn from_serde(
        method: Option<String>,
        context: impl Into<String>,
        err: serde_json::Error,
    ) -> Self {
        Self::new(method, context, err.to_string())
    }
}

impl fmt::Display for AcpParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(method) = &self.method {
            write!(
                f,
                "Parse error in method '{}': {}: {}",
                method, self.context, self.message
            )
        } else {
            write!(f, "Parse error: {}: {}", self.context, self.message)
        }
    }
}

impl std::error::Error for AcpParseError {}

pub fn parse_acp_message(json: &Value) -> Result<AcpMessage, AcpParseError> {
    let method = json.get("method").and_then(|m| m.as_str()).map(String::from);
    if let Some(method_str) = method.as_deref() {
        return parse_request_or_notification(json, method_str);
    }
    if json.get("id").is_some() {
        return parse_response(json);
    }
    Ok(AcpMessage::Unknown { raw: json.clone() })
}

fn parse_request_or_notification(json: &Value, method: &str) -> Result<AcpMessage, AcpParseError> {
    let params = json.get("params");
    let id = json.get("id");

    if let Some(custom_method) = method.strip_prefix('_') {
        let params_value = params
            .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
        return if let Some(request_id) = id {
            Ok(AcpMessage::ExtRequest {
                id: request_id.clone(),
                method: custom_method.to_string(),
                params: params_value.clone(),
            })
        } else {
            Ok(AcpMessage::ExtNotification {
                method: custom_method.to_string(),
                params: params_value.clone(),
            })
        };
    }

    match method {
        SESSION_UPDATE_METHOD => {
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let notification: SessionNotification = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::SessionUpdate(notification))
        }
        TERMINAL_CREATE_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: CreateTerminalRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::TerminalCreate {
                id: request_id.clone(),
                request,
            })
        }
        TERMINAL_OUTPUT_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: TerminalOutputRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::TerminalOutput {
                id: request_id.clone(),
                request,
            })
        }
        TERMINAL_RELEASE_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: ReleaseTerminalRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::TerminalRelease {
                id: request_id.clone(),
                request,
            })
        }
        TERMINAL_KILL_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: KillTerminalCommandRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::TerminalKill {
                id: request_id.clone(),
                request,
            })
        }
        TERMINAL_WAIT_FOR_EXIT_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: WaitForTerminalExitRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::TerminalWaitForExit {
                id: request_id.clone(),
                request,
            })
        }
        REQUEST_PERMISSION_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: RequestPermissionRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::RequestPermission {
                id: request_id.clone(),
                request,
            })
        }
        FS_READ_TEXT_FILE_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: ReadTextFileRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::ReadTextFile {
                id: request_id.clone(),
                request,
            })
        }
        FS_WRITE_TEXT_FILE_METHOD => {
            let request_id =
                id.ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "id"))?;
            let params_value = params
                .ok_or_else(|| AcpParseError::missing_field(Some(method.to_string()), "params"))?;
            let request: WriteTextFileRequest = serde_json::from_value(params_value.clone())
                .map_err(|e| AcpParseError::from_serde(Some(method.to_string()), "params", e))?;
            Ok(AcpMessage::WriteTextFile {
                id: request_id.clone(),
                request,
            })
        }
        _ => Ok(AcpMessage::Unknown { raw: json.clone() }),
    }
}

fn parse_response(json: &Value) -> Result<AcpMessage, AcpParseError> {
    let id = json.get("id").ok_or_else(|| AcpParseError::missing_field(None, "id"))?;

    if let Some(error_value) = json.get("error") {
        let error: AcpError = serde_json::from_value(error_value.clone())
            .map_err(|e| AcpParseError::from_serde(None, "error", e))?;
        return Ok(AcpMessage::ErrorResponse {
            id: id.clone(),
            error,
        });
    }

    let result = json.get("result").ok_or_else(|| {
        AcpParseError::invalid_structure(None, "response must have either 'result' or 'error'")
    })?;

    if result.get("protocolVersion").is_some() {
        let response: InitializeResponse = serde_json::from_value(result.clone())
            .map_err(|e| AcpParseError::from_serde(None, "result", e))?;
        return Ok(AcpMessage::InitializeResponse {
            id: id.clone(),
            response,
        });
    }

    if result.get("sessionId").is_some() {
        let response: NewSessionResponse = serde_json::from_value(result.clone())
            .map_err(|e| AcpParseError::from_serde(None, "result", e))?;
        return Ok(AcpMessage::NewSessionResponse {
            id: id.clone(),
            response,
        });
    }

    // ACP spec uses camelCase ("stopReason"), but some agents may send snake_case
    // ("stop_reason"). Accept both to avoid misclassifying prompt responses as Unknown.
    let has_stop_reason = result.get("stopReason").is_some();
    let has_snake_case_stop_reason = !has_stop_reason && result.get("stop_reason").is_some();

    if has_stop_reason || has_snake_case_stop_reason {
        // Normalize to camelCase for PromptResponse deserialization, which expects
        // "stopReason" per #[serde(rename_all = "camelCase")].
        let normalized = if has_snake_case_stop_reason {
            let mut obj = result.clone();
            if let Some(map) = obj.as_object_mut() {
                if let Some(val) = map.remove("stop_reason") {
                    map.insert("stopReason".to_string(), val);
                }
            }
            obj
        } else {
            result.clone()
        };

        let response: PromptResponse = serde_json::from_value(normalized)
            .map_err(|e| AcpParseError::from_serde(None, "result", e))?;
        return Ok(AcpMessage::PromptResponse {
            id: id.clone(),
            response,
        });
    }

    Ok(AcpMessage::Unknown { raw: json.clone() })
}

pub fn extract_session_id(json: &Value) -> Option<String> {
    json.get("params")
        .and_then(|p| p.get("sessionId"))
        .and_then(|s| s.as_str())
        .or_else(|| json.get("result").and_then(|r| r.get("sessionId")).and_then(|s| s.as_str()))
        .map(String::from)
}

pub fn is_terminal_create(json: &Value) -> bool {
    json.get("method")
        .and_then(|m| m.as_str())
        .map(|method| method == TERMINAL_CREATE_METHOD)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Verifies that a response with camelCase "stopReason" is classified as PromptResponse.
    #[test]
    fn prompt_response_with_camel_case_stop_reason() {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": { "stopReason": "end_turn" }
        });
        let parsed = parse_acp_message(&msg).unwrap();
        assert!(
            matches!(parsed, AcpMessage::PromptResponse { .. }),
            "Expected PromptResponse, got {parsed:?}"
        );
    }

    /// Verifies that a response with snake_case "stop_reason" is also classified
    /// as PromptResponse (not Unknown). Some agents use snake_case instead of
    /// the ACP-standard camelCase.
    #[test]
    fn prompt_response_with_snake_case_stop_reason() {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": { "stop_reason": "end_turn" }
        });
        let parsed = parse_acp_message(&msg).unwrap();
        assert!(
            matches!(parsed, AcpMessage::PromptResponse { .. }),
            "Expected PromptResponse, got {parsed:?}"
        );
    }

    /// Verifies that a response WITHOUT any stop reason falls to Unknown.
    /// (The deterministic path via take_pending_prompt_response_status still catches these.)
    #[test]
    fn response_without_stop_reason_is_unknown() {
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": { "content": [{"type": "text", "text": "Hello"}] }
        });
        let parsed = parse_acp_message(&msg).unwrap();
        assert!(
            matches!(parsed, AcpMessage::Unknown { .. }),
            "Expected Unknown, got {parsed:?}"
        );
    }

    /// Verifies that session/update notifications are correctly typed.
    #[test]
    fn session_update_notification() {
        // SessionUpdate uses internally-tagged enum with tag="sessionUpdate"
        // placed inside the "update" field of SessionNotification.
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Hello" }
                }
            }
        });
        let parsed = parse_acp_message(&msg).unwrap();
        assert!(
            matches!(parsed, AcpMessage::SessionUpdate { .. }),
            "Expected SessionUpdate, got {parsed:?}"
        );
    }

    /// Verifies that messages with neither method nor id fall to Unknown.
    #[test]
    fn bare_json_is_unknown() {
        let msg = json!({"data": "something"});
        let parsed = parse_acp_message(&msg).unwrap();
        assert!(matches!(parsed, AcpMessage::Unknown { .. }));
    }
}
