// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop artifact manifest types: schema for screenshots, videos, and OCR
//! output produced during desktop automation sessions.
//!
//! Each artifact entry records its type, path, dimensions/duration where
//! applicable, and session context. The manifest can be validated to ensure
//! type-specific constraints are met.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 1. Artifact type enumeration
// ---------------------------------------------------------------------------

/// Type of artifact produced by a desktop session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactType {
    Screenshot,
    Video,
    Ocr,
}

// ---------------------------------------------------------------------------
// 2. Artifact entry
// ---------------------------------------------------------------------------

/// A single artifact entry in the manifest.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactEntry {
    /// Artifact type
    #[serde(rename = "type")]
    pub artifact_type: ArtifactType,
    /// Path relative to the session artifacts directory
    pub path: String,
    /// MIME type (e.g., "image/png", "video/mp4", "application/json")
    pub mime_type: String,
    /// Timestamp when the artifact was created (ISO 8601)
    pub created_at: String,
    /// Image dimensions [width, height] — for screenshots and video
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<[u32; 2]>,
    /// Video duration in seconds — for video artifacts only
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    /// Frame count — for video artifacts only
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_count: Option<u32>,
    /// File size in bytes
    pub size_bytes: u64,
}

impl ArtifactEntry {
    /// Validate that required fields are non-empty and type-specific
    /// constraints are satisfied.
    ///
    /// - All entries: `path`, `mime_type`, and `created_at` must be non-empty.
    /// - Screenshots: `dimensions` must be present.
    /// - Videos: `dimensions` and `duration_secs` must be present.
    /// - OCR: no additional constraints beyond the common ones.
    pub fn validate(&self) -> Result<(), String> {
        if self.path.is_empty() {
            return Err("path must not be empty".into());
        }
        if self.mime_type.is_empty() {
            return Err("mime_type must not be empty".into());
        }
        if self.created_at.is_empty() {
            return Err("created_at must not be empty".into());
        }

        match self.artifact_type {
            ArtifactType::Screenshot => {
                if self.dimensions.is_none() {
                    return Err("screenshot artifacts must have dimensions".into());
                }
            }
            ArtifactType::Video => {
                if self.dimensions.is_none() {
                    return Err("video artifacts must have dimensions".into());
                }
                if self.duration_secs.is_none() {
                    return Err("video artifacts must have duration_secs".into());
                }
            }
            ArtifactType::Ocr => {
                // No additional constraints for OCR artifacts
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 3. Artifact manifest
// ---------------------------------------------------------------------------

/// The artifact manifest for a desktop session.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactManifest {
    /// Session ID this manifest belongs to
    pub session_id: String,
    /// Host ID where artifacts were produced
    pub host_id: String,
    /// Root directory for artifacts
    pub artifacts_dir: String,
    /// List of artifact entries
    pub artifacts: Vec<ArtifactEntry>,
}

impl ArtifactManifest {
    /// Validate the manifest: check that top-level required fields are
    /// non-empty and that every artifact entry passes its own validation.
    pub fn validate(&self) -> Result<(), String> {
        if self.session_id.is_empty() {
            return Err("session_id must not be empty".into());
        }
        if self.host_id.is_empty() {
            return Err("host_id must not be empty".into());
        }
        if self.artifacts_dir.is_empty() {
            return Err("artifacts_dir must not be empty".into());
        }

        for (i, entry) in self.artifacts.iter().enumerate() {
            entry.validate().map_err(|e| format!("artifact[{i}]: {e}"))?;
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- Helper constructors -------------------------------------------------

    fn make_screenshot_entry() -> ArtifactEntry {
        ArtifactEntry {
            artifact_type: ArtifactType::Screenshot,
            path: "screenshots/step-001.png".into(),
            mime_type: "image/png".into(),
            created_at: "2025-07-01T12:00:00Z".into(),
            dimensions: Some([1920, 1080]),
            duration_secs: None,
            frame_count: None,
            size_bytes: 245_760,
        }
    }

    fn make_video_entry() -> ArtifactEntry {
        ArtifactEntry {
            artifact_type: ArtifactType::Video,
            path: "recordings/session.mp4".into(),
            mime_type: "video/mp4".into(),
            created_at: "2025-07-01T12:05:00Z".into(),
            dimensions: Some([1920, 1080]),
            duration_secs: Some(30.5),
            frame_count: Some(915),
            size_bytes: 5_242_880,
        }
    }

    fn make_ocr_entry() -> ArtifactEntry {
        ArtifactEntry {
            artifact_type: ArtifactType::Ocr,
            path: "ocr/step-001.json".into(),
            mime_type: "application/json".into(),
            created_at: "2025-07-01T12:00:01Z".into(),
            dimensions: None,
            duration_secs: None,
            frame_count: None,
            size_bytes: 4_096,
        }
    }

    fn make_manifest(artifacts: Vec<ArtifactEntry>) -> ArtifactManifest {
        ArtifactManifest {
            session_id: "sess-042".into(),
            host_id: "host-linux-01".into(),
            artifacts_dir: "/var/lib/ah/sessions/sess-042/artifacts".into(),
            artifacts,
        }
    }

    // -----------------------------------------------------------------------
    // test_artifact_manifest_schema_validates
    // -----------------------------------------------------------------------

    #[test]
    fn test_artifact_manifest_schema_validates() {
        let screenshot = make_screenshot_entry();
        let video = make_video_entry();
        let ocr = make_ocr_entry();

        // Each entry validates on its own
        screenshot.validate().unwrap();
        video.validate().unwrap();
        ocr.validate().unwrap();

        // Full manifest validates
        let manifest = make_manifest(vec![screenshot, video, ocr]);
        manifest.validate().unwrap();
    }

    // -----------------------------------------------------------------------
    // Round-trip serialization
    // -----------------------------------------------------------------------

    #[test]
    fn test_artifact_entry_round_trip() {
        for entry in &[
            make_screenshot_entry(),
            make_video_entry(),
            make_ocr_entry(),
        ] {
            let json = serde_json::to_string(entry).unwrap();
            let deserialized: ArtifactEntry = serde_json::from_str(&json).unwrap();
            assert_eq!(*entry, deserialized);
        }
    }

    #[test]
    fn test_artifact_manifest_round_trip() {
        let manifest = make_manifest(vec![
            make_screenshot_entry(),
            make_video_entry(),
            make_ocr_entry(),
        ]);
        let json = serde_json::to_string_pretty(&manifest).unwrap();
        let deserialized: ArtifactManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(manifest, deserialized);
    }

    // -----------------------------------------------------------------------
    // camelCase JSON output
    // -----------------------------------------------------------------------

    #[test]
    fn test_artifact_manifest_camel_case_json() {
        let manifest = make_manifest(vec![make_video_entry()]);
        let json = serde_json::to_string(&manifest).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let obj = value.as_object().unwrap();

        // Top-level fields are camelCase
        assert!(obj.contains_key("sessionId"));
        assert!(obj.contains_key("hostId"));
        assert!(obj.contains_key("artifactsDir"));
        assert!(obj.contains_key("artifacts"));
        // snake_case must not appear
        assert!(!obj.contains_key("session_id"));
        assert!(!obj.contains_key("host_id"));
        assert!(!obj.contains_key("artifacts_dir"));

        // Entry-level fields
        let entry_obj = obj["artifacts"][0].as_object().unwrap();
        assert!(entry_obj.contains_key("type"));
        assert!(entry_obj.contains_key("mimeType"));
        assert!(entry_obj.contains_key("createdAt"));
        assert!(entry_obj.contains_key("sizeBytes"));
        assert!(entry_obj.contains_key("durationSecs"));
        assert!(entry_obj.contains_key("frameCount"));
        assert!(!entry_obj.contains_key("mime_type"));
        assert!(!entry_obj.contains_key("created_at"));
        assert!(!entry_obj.contains_key("size_bytes"));
        assert!(!entry_obj.contains_key("artifact_type"));
    }

    // -----------------------------------------------------------------------
    // ArtifactType serialization (snake_case)
    // -----------------------------------------------------------------------

    #[test]
    fn test_artifact_type_serialization() {
        assert_eq!(
            serde_json::to_string(&ArtifactType::Screenshot).unwrap(),
            "\"screenshot\""
        );
        assert_eq!(
            serde_json::to_string(&ArtifactType::Video).unwrap(),
            "\"video\""
        );
        assert_eq!(
            serde_json::to_string(&ArtifactType::Ocr).unwrap(),
            "\"ocr\""
        );

        // Deserialize back
        assert_eq!(
            serde_json::from_str::<ArtifactType>("\"screenshot\"").unwrap(),
            ArtifactType::Screenshot
        );
        assert_eq!(
            serde_json::from_str::<ArtifactType>("\"video\"").unwrap(),
            ArtifactType::Video
        );
        assert_eq!(
            serde_json::from_str::<ArtifactType>("\"ocr\"").unwrap(),
            ArtifactType::Ocr
        );
    }

    // -----------------------------------------------------------------------
    // Optional fields handled correctly
    // -----------------------------------------------------------------------

    #[test]
    fn test_optional_fields_omitted_when_none() {
        let ocr = make_ocr_entry();
        let json = serde_json::to_string(&ocr).unwrap();
        // OCR has no dimensions, duration, or frame_count
        assert!(!json.contains("dimensions"));
        assert!(!json.contains("durationSecs"));
        assert!(!json.contains("frameCount"));
    }

    #[test]
    fn test_optional_fields_present_when_set() {
        let video = make_video_entry();
        let json = serde_json::to_string(&video).unwrap();
        assert!(json.contains("\"dimensions\""));
        assert!(json.contains("\"durationSecs\""));
        assert!(json.contains("\"frameCount\""));
    }

    #[test]
    fn test_deserialization_with_missing_optional_fields() {
        let json = r#"{
            "type": "ocr",
            "path": "ocr/output.json",
            "mimeType": "application/json",
            "createdAt": "2025-07-01T12:00:00Z",
            "sizeBytes": 1024
        }"#;
        let entry: ArtifactEntry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.artifact_type, ArtifactType::Ocr);
        assert!(entry.dimensions.is_none());
        assert!(entry.duration_secs.is_none());
        assert!(entry.frame_count.is_none());
    }

    // -----------------------------------------------------------------------
    // Invalid payloads rejected (missing required fields)
    // -----------------------------------------------------------------------

    #[test]
    fn test_invalid_payload_missing_type() {
        let json = r#"{
            "path": "screenshots/x.png",
            "mimeType": "image/png",
            "createdAt": "2025-07-01T12:00:00Z",
            "sizeBytes": 100
        }"#;
        assert!(serde_json::from_str::<ArtifactEntry>(json).is_err());
    }

    #[test]
    fn test_invalid_payload_missing_path() {
        let json = r#"{
            "type": "screenshot",
            "mimeType": "image/png",
            "createdAt": "2025-07-01T12:00:00Z",
            "sizeBytes": 100
        }"#;
        assert!(serde_json::from_str::<ArtifactEntry>(json).is_err());
    }

    #[test]
    fn test_invalid_payload_missing_mime_type() {
        let json = r#"{
            "type": "screenshot",
            "path": "screenshots/x.png",
            "createdAt": "2025-07-01T12:00:00Z",
            "sizeBytes": 100
        }"#;
        assert!(serde_json::from_str::<ArtifactEntry>(json).is_err());
    }

    #[test]
    fn test_invalid_payload_missing_size_bytes() {
        let json = r#"{
            "type": "screenshot",
            "path": "screenshots/x.png",
            "mimeType": "image/png",
            "createdAt": "2025-07-01T12:00:00Z"
        }"#;
        assert!(serde_json::from_str::<ArtifactEntry>(json).is_err());
    }

    #[test]
    fn test_invalid_payload_wrong_type_value() {
        let json = r#"{
            "type": "audio",
            "path": "audio/clip.wav",
            "mimeType": "audio/wav",
            "createdAt": "2025-07-01T12:00:00Z",
            "sizeBytes": 100
        }"#;
        assert!(serde_json::from_str::<ArtifactEntry>(json).is_err());
    }

    #[test]
    fn test_invalid_manifest_missing_session_id() {
        let json = r#"{
            "hostId": "host-01",
            "artifactsDir": "/tmp/artifacts",
            "artifacts": []
        }"#;
        assert!(serde_json::from_str::<ArtifactManifest>(json).is_err());
    }

    // -----------------------------------------------------------------------
    // Validation catches type-specific constraint violations
    // -----------------------------------------------------------------------

    #[test]
    fn test_validation_screenshot_missing_dimensions() {
        let mut entry = make_screenshot_entry();
        entry.dimensions = None;
        let err = entry.validate().unwrap_err();
        assert!(
            err.contains("dimensions"),
            "Expected dimensions error, got: {err}"
        );
    }

    #[test]
    fn test_validation_video_missing_dimensions() {
        let mut entry = make_video_entry();
        entry.dimensions = None;
        let err = entry.validate().unwrap_err();
        assert!(
            err.contains("dimensions"),
            "Expected dimensions error, got: {err}"
        );
    }

    #[test]
    fn test_validation_video_missing_duration() {
        let mut entry = make_video_entry();
        entry.duration_secs = None;
        let err = entry.validate().unwrap_err();
        assert!(
            err.contains("duration_secs"),
            "Expected duration error, got: {err}"
        );
    }

    #[test]
    fn test_validation_empty_path() {
        let mut entry = make_ocr_entry();
        entry.path = String::new();
        let err = entry.validate().unwrap_err();
        assert!(err.contains("path"), "Expected path error, got: {err}");
    }

    #[test]
    fn test_validation_empty_mime_type() {
        let mut entry = make_ocr_entry();
        entry.mime_type = String::new();
        let err = entry.validate().unwrap_err();
        assert!(
            err.contains("mime_type"),
            "Expected mime_type error, got: {err}"
        );
    }

    #[test]
    fn test_validation_empty_created_at() {
        let mut entry = make_ocr_entry();
        entry.created_at = String::new();
        let err = entry.validate().unwrap_err();
        assert!(
            err.contains("created_at"),
            "Expected created_at error, got: {err}"
        );
    }

    #[test]
    fn test_manifest_validation_empty_session_id() {
        let mut manifest = make_manifest(vec![make_ocr_entry()]);
        manifest.session_id = String::new();
        let err = manifest.validate().unwrap_err();
        assert!(
            err.contains("session_id"),
            "Expected session_id error, got: {err}"
        );
    }

    #[test]
    fn test_manifest_validation_empty_host_id() {
        let mut manifest = make_manifest(vec![make_ocr_entry()]);
        manifest.host_id = String::new();
        let err = manifest.validate().unwrap_err();
        assert!(
            err.contains("host_id"),
            "Expected host_id error, got: {err}"
        );
    }

    #[test]
    fn test_manifest_validation_empty_artifacts_dir() {
        let mut manifest = make_manifest(vec![make_ocr_entry()]);
        manifest.artifacts_dir = String::new();
        let err = manifest.validate().unwrap_err();
        assert!(
            err.contains("artifacts_dir"),
            "Expected artifacts_dir error, got: {err}"
        );
    }

    #[test]
    fn test_manifest_validation_propagates_entry_errors() {
        let mut bad_screenshot = make_screenshot_entry();
        bad_screenshot.dimensions = None; // violates screenshot constraint
        let manifest = make_manifest(vec![make_ocr_entry(), bad_screenshot]);
        let err = manifest.validate().unwrap_err();
        assert!(
            err.contains("artifact[1]"),
            "Expected indexed error, got: {err}"
        );
        assert!(err.contains("dimensions"));
    }

    #[test]
    fn test_manifest_validation_empty_artifacts_ok() {
        let manifest = make_manifest(vec![]);
        manifest.validate().unwrap();
    }
}
