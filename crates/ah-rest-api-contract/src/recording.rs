// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 — AHR upstream recording streaming contract.
//!
//! `POST /api/v1/sessions/{id}/recording/append` and
//! `POST /api/v1/sessions/{id}/recording/finalize` request/response shapes.

use serde::{Deserialize, Serialize};

/// Body for `POST /api/v1/sessions/{id}/recording/append`.
///
/// `frames` is a concatenation of length-prefixed AHR record frames in the
/// same on-disk wire layout described in `ah-agent-record.md`. Each frame
/// is `u32 little-endian length || record_bytes`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingAppendRequest {
    #[serde(with = "serde_bytes")]
    pub frames: Vec<u8>,
    #[serde(alias = "lastEventSeq")]
    pub last_event_seq: u64,
}

/// Response for `POST /api/v1/sessions/{id}/recording/append`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingAppendResponse {
    pub acknowledged_seq: u64,
}

/// Body for `POST /api/v1/sessions/{id}/recording/finalize`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingFinalizeRequest {
    pub final_event_seq: u64,
}

/// Response for `POST /api/v1/sessions/{id}/recording/finalize`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RecordingFinalizeResponse {
    pub finalized_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// J1 — wire/contract round-trip for the append request/response.
    #[test]
    fn append_request_roundtrips_through_json() {
        let req = RecordingAppendRequest {
            frames: vec![0x01, 0x02, 0x03, 0xff, 0x00, 0x42],
            last_event_seq: 17,
        };
        let json = serde_json::to_string(&req).expect("serialize");
        let back: RecordingAppendRequest = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, req);
    }

    #[test]
    fn append_response_roundtrips_through_json() {
        let resp = RecordingAppendResponse {
            acknowledged_seq: 99,
        };
        let json = serde_json::to_string(&resp).expect("serialize");
        let back: RecordingAppendResponse = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, resp);
    }

    #[test]
    fn finalize_request_response_roundtrip() {
        let req = RecordingFinalizeRequest {
            final_event_seq: 250,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: RecordingFinalizeRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);

        let resp = RecordingFinalizeResponse {
            finalized_at: "2026-05-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: RecordingFinalizeResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back, resp);
    }

    #[test]
    fn empty_frames_buffer_roundtrips() {
        let req = RecordingAppendRequest {
            frames: Vec::new(),
            last_event_seq: 0,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: RecordingAppendRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
    }
}
