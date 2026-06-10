// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `get_console` (§3.9). OCI-3 multi-shape + AZ-4 expiring URLs.

use crate::PROTOCOL_VERSION;
use crate::auth::Auth;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GetConsoleRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    pub vm_id: String,
    /// Which shapes the caller wants. Adapter MAY return fewer if the
    /// cloud does not support a requested shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shape: Vec<ConsoleShape>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleShape {
    Text,
    Image,
    Url,
    Ssh,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GetConsoleResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_text: Option<ConsoleText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_image: Option<ConsoleImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_url: Option<ConsoleUrl>,
    /// OCI-3: pre-built ssh command (e.g. `ssh -i … opc@…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console_ssh_command: Option<String>,
}

impl GetConsoleResponse {
    /// At least one variant MUST be populated; this guards adapters
    /// against returning a fully-empty response (which would otherwise
    /// look like a success).
    pub fn has_any_artifact(&self) -> bool {
        self.console_text.is_some()
            || self.console_image.is_some()
            || self.console_url.is_some()
            || self.console_ssh_command.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsoleText {
    pub content: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsoleImage {
    pub url: String,
    pub content_type: String,
    /// AZ-4: SAS URLs expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsoleUrl {
    pub url: String,
    /// AZ-4 / OS-novnc 5-minute window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl GetConsoleRequest {
    pub fn sample() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: "console-1".into(),
            auth: None,
            vm_id: "vm-1".into(),
            shape: vec![ConsoleShape::Text, ConsoleShape::Url],
        }
    }
}

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_console_request_roundtrip() {
        let r = GetConsoleRequest::sample();
        let s = serde_json::to_string(&r).unwrap();
        let back: GetConsoleRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn get_console_response_text_only() {
        let r = GetConsoleResponse {
            console_text: Some(ConsoleText {
                content: "boot ok".into(),
                truncated: false,
            }),
            console_image: None,
            console_url: None,
            console_ssh_command: None,
        };
        assert!(r.has_any_artifact());
        let s = serde_json::to_string(&r).unwrap();
        let back: GetConsoleResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn get_console_response_az4_expires() {
        let r = GetConsoleResponse {
            console_text: None,
            console_image: Some(ConsoleImage {
                url: "https://blob…/sig=…".into(),
                content_type: "image/png".into(),
                expires_at: Some("2026-06-10T01:00:00Z".into()),
            }),
            console_url: Some(ConsoleUrl {
                url: "https://novnc…".into(),
                expires_at: Some("2026-06-10T00:05:00Z".into()),
            }),
            console_ssh_command: Some("ssh opc@1.2.3.4".into()),
        };
        let s = serde_json::to_string(&r).unwrap();
        let back: GetConsoleResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn has_any_artifact_false_when_empty() {
        let r = GetConsoleResponse {
            console_text: None,
            console_image: None,
            console_url: None,
            console_ssh_command: None,
        };
        assert!(!r.has_any_artifact());
    }
}
