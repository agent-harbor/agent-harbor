// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bodies of the voice endpoint routes (`specs/REST-Service/API.md`
//! "Voice endpoints"), camelCase on the wire.

use serde::{Deserialize, Serialize};

/// The pairing routes' path.
pub const PAIRINGS_PATH: &str = "/api/v1/voice/endpoints/pairings";

/// `POST /api/v1/voice/endpoints/pairings`: an unpaired endpoint starts
/// pairing, signed with the key it sends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartPairing {
    pub device_name: String,
    /// The endpoint's Ed25519 public key, base64url.
    pub public_key: String,
    /// The endpoint's surface (Voice-Channel.md § Surface capabilities), with
    /// `kind = "endpoint"`; the hub validates it.
    pub surface: serde_json::Value,
    /// 32 random bytes, base64url.
    pub nonce: String,
}

/// The hub's `200` to [`StartPairing`] from a key that is already paired: the
/// endpoint missed its confirmation, and goes on as this id.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AlreadyPaired {
    pub endpoint_id: String,
}

/// The hub's `201` to [`StartPairing`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairingStarted {
    pub pairing_id: String,
    /// 32 random bytes, base64url.
    pub hub_nonce: String,
    /// RFC 3339.
    pub expires_at: String,
}

/// A pairing's state, as the endpoint is told it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    Pending,
    Paired,
    Cancelled,
}

/// `GET /api/v1/voice/endpoints/pairings/{pairingId}`, signed by the endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    pub state: PairingState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
}

/// `POST /api/v1/voice/endpoints/pairings/{pairingId}/confirm`, from a
/// trusted device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmPairing {
    pub code: String,
    pub room: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_are_camel_case_and_strict() {
        let start: StartPairing = serde_json::from_value(serde_json::json!({
            "deviceName": "kitchen-board", "publicKey": "k", "surface": {"kind": "endpoint"}, "nonce": "n"
        }))
        .unwrap();
        assert_eq!(start.device_name, "kitchen-board");
        assert!(
            serde_json::from_value::<StartPairing>(serde_json::json!({
                "deviceName": "x", "publicKey": "k", "surface": {}, "nonce": "n", "extra": 1
            }))
            .is_err()
        );
        let status = PairingStatus {
            state: PairingState::Paired,
            endpoint_id: Some("ep-1".into()),
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({"state": "paired", "endpointId": "ep-1"})
        );
        assert_eq!(
            serde_json::to_value(PairingStatus {
                state: PairingState::Pending,
                endpoint_id: None
            })
            .unwrap(),
            serde_json::json!({"state": "pending"})
        );
    }
}
