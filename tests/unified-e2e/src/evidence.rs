// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Evidence capture for the unified E2E test.
//!
//! Writes test artifacts to a dump directory for debugging failed tests.

use crate::orchestrator::TimelineExecutionResult;
use std::path::{Path, PathBuf};

/// Capture test evidence to a dump directory.
pub struct EvidenceCapture {
    dump_dir: PathBuf,
}

impl EvidenceCapture {
    /// Create a new evidence capture writing to the given directory.
    pub fn new(dump_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dump_dir = dump_dir.into();
        std::fs::create_dir_all(&dump_dir)?;
        Ok(Self { dump_dir })
    }

    /// Create from the AH_E2E_DUMP_DIR environment variable, or a default.
    pub fn from_env() -> std::io::Result<Self> {
        let dir =
            std::env::var("AH_E2E_DUMP_DIR").unwrap_or_else(|_| "dumps/unified-e2e".to_string());
        Self::new(dir)
    }

    /// Write the scenario YAML to the dump directory.
    pub fn write_scenario(&self, scenario_yaml: &str) -> std::io::Result<()> {
        std::fs::write(self.dump_dir.join("scenario.yaml"), scenario_yaml)
    }

    /// Write channel outbound evidence (captured from wiremock).
    pub fn write_channel_outbound(
        &self,
        channel: &str,
        messages: &[serde_json::Value],
    ) -> std::io::Result<()> {
        let path = self.dump_dir.join(format!("{channel}-outbound.jsonl"));
        let content: String = messages
            .iter()
            .map(|m| serde_json::to_string(m).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(path, content)
    }

    /// Write timeline execution result.
    pub fn write_execution_result(&self, result: &TimelineExecutionResult) -> std::io::Result<()> {
        let summary = format!(
            "# Unified E2E Test Evidence\n\n\
             ## Inbound Messages: {}\n\
             ## Presence Changes: {}\n\
             ## Channel Assertions Verified: {}\n\
             ## Role Events: {}\n\n\
             ### Role Event Details\n{}\n",
            result.inbound_messages.len(),
            result.presence_changes.len(),
            result.outbound_assertions_verified,
            result.role_events.len(),
            result
                .role_events
                .iter()
                .map(|(role, evt)| format!("- {role}: {evt}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        std::fs::write(self.dump_dir.join("SUMMARY.md"), summary)
    }

    /// Get the dump directory path.
    pub fn dump_dir(&self) -> &Path {
        &self.dump_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::TimelineExecutionResult;
    use ah_scenario_format::ChannelInboundData;
    use tempfile::TempDir;

    #[test]
    fn test_evidence_capture_creates_directory() {
        let tmp = TempDir::new().unwrap();
        let dump_dir = tmp.path().join("test-dump");
        let capture = EvidenceCapture::new(&dump_dir).unwrap();
        assert!(capture.dump_dir().exists());
    }

    #[test]
    fn test_evidence_write_scenario() {
        let tmp = TempDir::new().unwrap();
        let capture = EvidenceCapture::new(tmp.path().join("dump")).unwrap();
        capture.write_scenario("name: test\ntimeline: []").unwrap();
        assert!(capture.dump_dir().join("scenario.yaml").exists());
    }

    #[test]
    fn test_evidence_write_channel_outbound() {
        let tmp = TempDir::new().unwrap();
        let capture = EvidenceCapture::new(tmp.path().join("dump")).unwrap();
        let messages = vec![serde_json::json!({"text": "hello"})];
        capture.write_channel_outbound("slack", &messages).unwrap();
        let content =
            std::fs::read_to_string(capture.dump_dir().join("slack-outbound.jsonl")).unwrap();
        assert!(content.contains("hello"));
    }

    #[test]
    fn test_evidence_write_summary() {
        let tmp = TempDir::new().unwrap();
        let capture = EvidenceCapture::new(tmp.path().join("dump")).unwrap();
        let result = TimelineExecutionResult {
            inbound_messages: vec![ChannelInboundData {
                channel: "slack".to_string(),
                content: "test".to_string(),
                sender: None,
                thread_id: None,
            }],
            presence_changes: vec!["telegram".to_string()],
            outbound_assertions_verified: 2,
            role_events: vec![
                ("manager".to_string(), "llmResponse".to_string()),
                ("manager".to_string(), "complete".to_string()),
            ],
        };
        capture.write_execution_result(&result).unwrap();
        let summary = std::fs::read_to_string(capture.dump_dir().join("SUMMARY.md")).unwrap();
        assert!(summary.contains("Inbound Messages: 1"));
        assert!(summary.contains("Presence Changes: 1"));
        assert!(summary.contains("Channel Assertions Verified: 2"));
        assert!(summary.contains("Role Events: 2"));
    }
}
