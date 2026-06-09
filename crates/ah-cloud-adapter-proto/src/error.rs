// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured error vocabulary (§5).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    pub permanent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_hint_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// Canonical error codes (CV1 item 4). Adapters MAY add cloud-specific
/// codes prefixed with `vendor_<provider>_`; daemons treat unknown
/// codes as `internal_error` for retry logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Per-region vCPU / IP / volume quota hit. Non-permanent — retry
    /// in another region.
    QuotaExceeded,
    /// Cloud has no inventory for the requested shape in this zone.
    CapacityUnavailable,
    /// Credentials rejected by the cloud (4xx auth).
    AuthFailed,
    /// Credentials authenticated but IAM denied the action.
    PermissionDenied,
    /// Referenced `vm_id`/`snapshot_id`/`image_id` does not exist.
    NotFound,
    /// Concurrent mutation; retry after `retry_hint_ms`.
    Conflict,
    /// 5xx / connection reset / DNS hiccup.
    Transient,
    /// Cloud-side rate limit hit.
    Throttled,
    /// Op is mandatory but the adapter cannot perform it on this cloud.
    NotSupported,
    /// `NetworkSpec.kind` not implemented.
    NetworkKindUnsupported,
    /// `restore.target_vm_id` requested but adapter cannot do in-place
    /// restore.
    NotSupportedForExistingVm,
    /// Marketplace image requires manual licence acceptance.
    LicenseAcceptanceRequired,
    /// Request did not validate against schema for op/version.
    ProtocolError,
    /// Adapter does not implement the requested protocol version.
    ProtocolVersionUnsupported,
    /// OVH-4: the adapter needs the operator to visit a URL to
    /// authorise it. `details.consent_url` populated.
    BootstrapConsentRequired,
    /// Local config (env vars, files) is missing or malformed.
    AdapterMisconfigured,
    /// Adapter bug / unexpected SDK failure.
    InternalError,
}

impl ErrorCode {
    /// Whether this code is *typically* permanent. The authoritative
    /// signal is `Error.permanent`, but this fallback is useful for
    /// adapters that want to compute a default.
    pub fn typically_permanent(&self) -> bool {
        match self {
            ErrorCode::QuotaExceeded
            | ErrorCode::CapacityUnavailable
            | ErrorCode::Conflict
            | ErrorCode::Transient
            | ErrorCode::Throttled
            | ErrorCode::InternalError => false,
            ErrorCode::AuthFailed
            | ErrorCode::PermissionDenied
            | ErrorCode::NotFound
            | ErrorCode::NotSupported
            | ErrorCode::NetworkKindUnsupported
            | ErrorCode::NotSupportedForExistingVm
            | ErrorCode::LicenseAcceptanceRequired
            | ErrorCode::ProtocolError
            | ErrorCode::ProtocolVersionUnsupported
            | ErrorCode::BootstrapConsentRequired
            | ErrorCode::AdapterMisconfigured => true,
        }
    }

    /// Suggested exit code mapping for an adapter binary (§1 table).
    pub fn exit_code(&self, permanent: bool) -> i32 {
        match self {
            ErrorCode::ProtocolError | ErrorCode::ProtocolVersionUnsupported => 4,
            ErrorCode::AdapterMisconfigured => 3,
            _ if permanent => 2,
            _ => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn error_roundtrip() {
        let e = Error {
            code: ErrorCode::QuotaExceeded,
            message: "No vCPU in eu-west-1".into(),
            permanent: false,
            retry_hint_ms: Some(5_000),
            details: Some(json!({"region":"eu-west-1","requested_vcpu":8})),
        };
        let s = serde_json::to_string(&e).unwrap();
        assert!(s.contains("\"code\":\"quota_exceeded\""));
        let back: Error = serde_json::from_str(&s).unwrap();
        assert_eq!(e, back);
    }

    #[test]
    fn all_codes_roundtrip() {
        let codes = [
            ErrorCode::QuotaExceeded,
            ErrorCode::CapacityUnavailable,
            ErrorCode::AuthFailed,
            ErrorCode::PermissionDenied,
            ErrorCode::NotFound,
            ErrorCode::Conflict,
            ErrorCode::Transient,
            ErrorCode::Throttled,
            ErrorCode::NotSupported,
            ErrorCode::NetworkKindUnsupported,
            ErrorCode::NotSupportedForExistingVm,
            ErrorCode::LicenseAcceptanceRequired,
            ErrorCode::ProtocolError,
            ErrorCode::ProtocolVersionUnsupported,
            ErrorCode::BootstrapConsentRequired,
            ErrorCode::AdapterMisconfigured,
            ErrorCode::InternalError,
        ];
        for c in codes {
            let s = serde_json::to_string(&c).unwrap();
            let back: ErrorCode = serde_json::from_str(&s).unwrap();
            assert_eq!(c, back);
        }
    }

    #[test]
    fn typical_permanence_matches_explicit() {
        // Sanity: at least the textbook examples agree.
        assert!(!ErrorCode::QuotaExceeded.typically_permanent());
        assert!(ErrorCode::NotFound.typically_permanent());
    }

    #[test]
    fn exit_codes_match_table() {
        assert_eq!(ErrorCode::ProtocolError.exit_code(true), 4);
        assert_eq!(ErrorCode::AdapterMisconfigured.exit_code(true), 3);
        assert_eq!(ErrorCode::QuotaExceeded.exit_code(false), 1);
        assert_eq!(ErrorCode::NotFound.exit_code(true), 2);
    }
}
