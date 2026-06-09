// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH cloud-VM adapter protocol — wire types and contract-test battery.
//!
//! This crate is the Rust implementation of the
//! `specs/Public/Cloud-VM-Adapter-Protocol.md` design (CV13). Every
//! request and response struct is `#[derive(Serialize, Deserialize)]`
//! so adapter binaries can read a `Request` from stdin and write a
//! `Response` to stdout. The `Request` enum is tagged on the JSON
//! field `"op"` so the discriminator round-trips.
//!
//! See also `contract_test_battery` (re-exported below), which spawns
//! an adapter binary and exercises every op for contract conformance.

#![forbid(unsafe_code)]

pub mod auth;
pub mod capabilities;
pub mod console;
pub mod error;
pub mod image;
pub mod lifecycle;
pub mod locality;
pub mod provision;
pub mod restore;
pub mod snapshot;
pub mod version;
pub mod watch;

pub mod battery;

use serde::{Deserialize, Serialize};

/// Protocol version implemented by this crate. Bumped on incompatible
/// changes; capability bits handle additive evolution.
pub const PROTOCOL_VERSION: u32 = 1;

/// Top-level request envelope. The `op` field is the discriminator.
///
/// Adapters MUST reject requests whose `protocol_version` they do not
/// understand with `error.code = "protocol_version_unsupported"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Version(version::VersionRequest),
    Probe(version::ProbeRequest),
    Provision(Box<provision::ProvisionRequest>),
    Destroy(lifecycle::DestroyRequest),
    List(lifecycle::ListRequest),
    AttachDisk(lifecycle::AttachDiskRequest),
    SnapshotVolume(snapshot::SnapshotVolumeRequest),
    SnapshotVm(snapshot::SnapshotVmRequest),
    Restore(restore::RestoreRequest),
    GetConsole(console::GetConsoleRequest),
    WatchEvents(watch::WatchEventsRequest),
    BuildImage(image::BuildImageRequest),
    WaitOperation(lifecycle::WaitOperationRequest),
}

impl Request {
    /// Canonical op name for diagnostics / battery reports.
    pub fn op_name(&self) -> &'static str {
        match self {
            Request::Version(_) => "version",
            Request::Probe(_) => "probe",
            Request::Provision(_) => "provision",
            Request::Destroy(_) => "destroy",
            Request::List(_) => "list",
            Request::AttachDisk(_) => "attach_disk",
            Request::SnapshotVolume(_) => "snapshot_volume",
            Request::SnapshotVm(_) => "snapshot_vm",
            Request::Restore(_) => "restore",
            Request::GetConsole(_) => "get_console",
            Request::WatchEvents(_) => "watch_events",
            Request::BuildImage(_) => "build_image",
            Request::WaitOperation(_) => "wait_operation",
        }
    }

    /// All 13 canonical op names. Used by the contract-test battery to
    /// drive coverage; kept in sync with the `Request` enum at
    /// compile time via the unit tests at the bottom of this file.
    pub fn canonical_op_names() -> &'static [&'static str] {
        &[
            "version",
            "probe",
            "provision",
            "destroy",
            "list",
            "attach_disk",
            "snapshot_volume",
            "snapshot_vm",
            "restore",
            "get_console",
            "watch_events",
            "build_image",
            "wait_operation",
        ]
    }
}

/// Top-level response envelope. Either `result` or `error` is set,
/// never both. The `protocol_version` field is always the version the
/// adapter implements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(flatten)]
    pub body: ResponseBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResponseBody {
    Ok { result: serde_json::Value },
    Err { error: error::Error },
}

impl Response {
    pub fn ok(value: serde_json::Value) -> Self {
        Self::ok_with(None, value)
    }

    pub fn ok_with(request_id: Option<String>, value: serde_json::Value) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            body: ResponseBody::Ok { result: value },
        }
    }

    pub fn err(err: error::Error) -> Self {
        Self::err_with(None, err)
    }

    pub fn err_with(request_id: Option<String>, err: error::Error) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            body: ResponseBody::Err { error: err },
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self.body, ResponseBody::Ok { .. })
    }

    pub fn is_err(&self) -> bool {
        matches!(self.body, ResponseBody::Err { .. })
    }
}

// Re-exports for convenience.
pub use battery::{contract_test_battery, ContractTestReport, OpReport};
pub use error::{Error, ErrorCode};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Compile-time check that `canonical_op_names` matches the enum.
    /// New ops added to the enum will break this test until the array
    /// and the contract battery are updated.
    #[test]
    fn op_name_set_matches_canonical_list() {
        // Construct one variant of every op so any addition that
        // doesn't update `canonical_op_names()` will panic here.
        let all: Vec<Request> = vec![
            Request::Version(version::VersionRequest::default()),
            Request::Probe(version::ProbeRequest::default()),
            Request::Provision(Box::new(provision::ProvisionRequest::sample())),
            Request::Destroy(lifecycle::DestroyRequest::sample()),
            Request::List(lifecycle::ListRequest::default()),
            Request::AttachDisk(lifecycle::AttachDiskRequest::sample()),
            Request::SnapshotVolume(snapshot::SnapshotVolumeRequest::sample()),
            Request::SnapshotVm(snapshot::SnapshotVmRequest::sample()),
            Request::Restore(restore::RestoreRequest::sample()),
            Request::GetConsole(console::GetConsoleRequest::sample()),
            Request::WatchEvents(watch::WatchEventsRequest::default()),
            Request::BuildImage(image::BuildImageRequest::sample()),
            Request::WaitOperation(lifecycle::WaitOperationRequest::sample()),
        ];
        let names: Vec<&str> = all.iter().map(|r| r.op_name()).collect();
        assert_eq!(names, Request::canonical_op_names());
    }

    #[test]
    fn version_op_roundtrip() {
        let r = Request::Version(version::VersionRequest::default());
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains("\"op\":\"version\""));
        let back: Request = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn provision_op_roundtrip() {
        let r = Request::Provision(Box::new(provision::ProvisionRequest::sample()));
        let s = serde_json::to_string(&r).unwrap();
        let back: Request = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn unknown_op_is_rejected() {
        let json = r#"{"op":"defenestrate","protocol_version":1}"#;
        let res: Result<Request, _> = serde_json::from_str(json);
        assert!(res.is_err(), "unknown op must fail to parse");
    }

    #[test]
    fn empty_object_is_rejected() {
        let res: Result<Request, _> = serde_json::from_str("{}");
        assert!(res.is_err(), "missing op discriminator must fail");
    }

    #[test]
    fn response_ok_then_err_roundtrip() {
        let r1 = Response::ok(json!({"vm_id": "vm-1"}));
        let s = serde_json::to_string(&r1).unwrap();
        let back: Response = serde_json::from_str(&s).unwrap();
        assert_eq!(r1, back);

        let r2 = Response::err(error::Error {
            code: error::ErrorCode::QuotaExceeded,
            message: "no vcpus".into(),
            permanent: false,
            retry_hint_ms: Some(2_000),
            details: None,
        });
        let s = serde_json::to_string(&r2).unwrap();
        let back: Response = serde_json::from_str(&s).unwrap();
        assert_eq!(r2, back);
    }

    /// Reject a response that violates the ok/err exclusivity rule.
    /// We accept it on parse (untagged enum picks the first match)
    /// but the explicit constructors never produce it.
    #[test]
    fn response_constructors_are_exclusive() {
        let r_ok = Response::ok(json!({}));
        let r_err = Response::err(error::Error {
            code: error::ErrorCode::InternalError,
            message: "x".into(),
            permanent: false,
            retry_hint_ms: None,
            details: None,
        });
        assert!(r_ok.is_ok() && !r_ok.is_err());
        assert!(r_err.is_err() && !r_err.is_ok());
    }
}
