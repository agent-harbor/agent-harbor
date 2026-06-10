// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reference no-op cloud-VM adapter. Reads a single JSON request from
//! stdin, returns a canned (but well-shaped) response on stdout, and
//! exits. Used as the contract-test target for `ah-cloud-adapter-proto`
//! and as a stub backend for higher-level adapter integration tests.
//!
//! This binary deliberately does NOT perform any cloud-side IO.

use ah_cloud_adapter_proto::capabilities::{Capabilities, ImageVisibility, InVmIdentityKind};
use ah_cloud_adapter_proto::console::{ConsoleText, ConsoleUrl, GetConsoleResponse};
use ah_cloud_adapter_proto::error::{Error, ErrorCode};
use ah_cloud_adapter_proto::image::BuildImageResponse;
use ah_cloud_adapter_proto::lifecycle::{
    AttachDiskResponse, DestroyResponse, ListResponse, WaitOperationResponse, WaitOperationState,
};
use ah_cloud_adapter_proto::provision::{
    ConcreteImageRef, CostReport, ImageRefKind, ProvisionResponseAsync, ProvisionResponseSync,
    ProvisionedState, SshHostKey,
};
use ah_cloud_adapter_proto::restore::RestoreResponse;
use ah_cloud_adapter_proto::snapshot::{
    SnapshotVmResponse, SnapshotVolumeResponse, SourceVmStateAfter, VolumeSnapshot,
};
use ah_cloud_adapter_proto::version::{ProbeResponse, VersionResponse};
use ah_cloud_adapter_proto::watch::{Event, EventKind};
use ah_cloud_adapter_proto::{PROTOCOL_VERSION, Request, Response};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::process::ExitCode;

const ADAPTER_NAME: &str = "ah-cloud-noop";
const ADAPTER_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let mut input = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut input) {
        return write_protocol_error(format!("could not read stdin: {e}"));
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return write_protocol_error("empty request".into());
    }

    let req: Request = match serde_json::from_str(trimmed) {
        Ok(r) => r,
        Err(e) => {
            return write_envelope_error(
                Error {
                    code: ErrorCode::ProtocolError,
                    message: format!("could not parse request: {e}"),
                    permanent: true,
                    retry_hint_ms: None,
                    details: Some(json!({"raw_len": trimmed.len()})),
                },
                None,
            );
        }
    };

    match dispatch(req) {
        Ok(value) => write_response_ok(value),
        Err(err) => write_envelope_error(err, None),
    }
}

fn dispatch(req: Request) -> Result<Value, Error> {
    match req {
        Request::Version(_) => Ok(serde_json::to_value(VersionResponse {
            protocol_version: PROTOCOL_VERSION,
            adapter_name: ADAPTER_NAME.into(),
            adapter_version: ADAPTER_VERSION.into(),
            supported_protocol_versions: vec![PROTOCOL_VERSION],
        })
        .unwrap()),

        Request::Probe(_) => {
            let caps = Capabilities {
                in_vm_identity: vec![
                    InVmIdentityKind::SharedSecret,
                    InVmIdentityKind::Oidc,
                    InVmIdentityKind::X509Chain,
                    InVmIdentityKind::K8sProjectedToken,
                    InVmIdentityKind::NomadWorkloadIdentity,
                ],
                image_visibility_states: vec![
                    ImageVisibility::Private,
                    ImageVisibility::Shared,
                    ImageVisibility::Community,
                    ImageVisibility::Public,
                ],
                runtime_probed: true,
                ..Capabilities::noop()
            };
            Ok(serde_json::to_value(ProbeResponse {
                protocol_version: PROTOCOL_VERSION,
                capabilities: caps,
                accepted_auth_kinds: vec!["shared_secret".into(), "oidc".into()],
            })
            .unwrap())
        }

        Request::Provision(req) => {
            if req.r#async {
                Ok(serde_json::to_value(ProvisionResponseAsync {
                    operation_handle: "op-noop-1".into(),
                    expected_terminal_state: ProvisionedState::Running,
                    percent_complete: Some(0.0),
                })
                .unwrap())
            } else {
                Ok(serde_json::to_value(ProvisionResponseSync {
                    vm_id: "vm-noop-1".into(),
                    cloud_resource_uri: Some("noop://vms/vm-noop-1".into()),
                    public_ip: Some("203.0.113.1".into()),
                    internal_ip: Some("10.0.0.1".into()),
                    ssh_host_keys: vec![SshHostKey {
                        algo: "ssh-ed25519".into(),
                        fingerprint: "SHA256:NOOP".into(),
                    }],
                    achieved_image_ref: ConcreteImageRef {
                        kind: ImageRefKind::Concrete,
                        id: req.image_ref.id.clone(),
                    },
                    achieved_ttl: None,
                    cost: Some(CostReport {
                        currency: "USD".into(),
                        estimated_hourly_cents: Some(0),
                        actual_billed_cents: Some(0),
                        is_authoritative: true,
                        period_start: None,
                        period_end: None,
                    }),
                    expires_at: None,
                    state: ProvisionedState::Running,
                })
                .unwrap())
            }
        }

        Request::Destroy(_) => Ok(serde_json::to_value(DestroyResponse {
            destroyed_at: "2026-06-10T00:00:00Z".into(),
            billing_seconds: Some(0),
            cost: None,
        })
        .unwrap()),

        Request::List(_) => Ok(serde_json::to_value(ListResponse {
            vms: vec![],
            next_page_token: None,
        })
        .unwrap()),

        Request::AttachDisk(req) => Ok(serde_json::to_value(AttachDiskResponse {
            disk_handle: format!("dh-{}", req.vm_id),
            device_path: req.device_hint,
            hot_plug: false,
        })
        .unwrap()),

        Request::SnapshotVolume(req) => Ok(serde_json::to_value(SnapshotVolumeResponse {
            snapshots: vec![VolumeSnapshot {
                snapshot_id: "snap-noop-1".into(),
                volume_id: req.volume_ids.first().cloned().unwrap_or_else(|| "vol-noop-1".into()),
                size_gib: 10,
                created_at: "2026-06-10T00:00:00Z".into(),
                incremental: true,
            }],
        })
        .unwrap()),

        Request::SnapshotVm(req) => Ok(serde_json::to_value(SnapshotVmResponse {
            image_id: "img-noop-1".into(),
            source_vm_id: req.vm_id.clone(),
            source_vm_state_after: SourceVmStateAfter::Running,
            brief_downtime_seconds: Some(0),
        })
        .unwrap()),

        Request::Restore(_) => Ok(serde_json::to_value(RestoreResponse::Vm {
            vm_id: "vm-noop-restored".into(),
            new_vm_id_differs_from_target: true,
        })
        .unwrap()),

        Request::GetConsole(_) => Ok(serde_json::to_value(GetConsoleResponse {
            console_text: Some(ConsoleText {
                content: "noop adapter — no real console".into(),
                truncated: false,
            }),
            console_image: None,
            console_url: Some(ConsoleUrl {
                url: "noop://console".into(),
                expires_at: None,
            }),
            console_ssh_command: None,
        })
        .unwrap()),

        Request::WatchEvents(_) => {
            // Streaming op: write a single StreamEnd and exit.
            let evt = Event {
                ts: "2026-06-10T00:00:00Z".into(),
                vm_id: "".into(),
                kind: EventKind::StreamEnd,
                warning_seconds: None,
                details: Default::default(),
            };
            let line = serde_json::to_string(&evt).unwrap();
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            // Special-case: do NOT also write the standard Response
            // envelope for this op; the contract battery treats every
            // stdout line as an Event.
            let _ = writeln!(lock, "{line}");
            // Mark "ok" to skip the standard write path below.
            #[allow(clippy::needless_return)]
            // explicit return clarifies the sentinel-error control flow
            return Err(Error {
                code: ErrorCode::InternalError, // sentinel that we handled it
                message: "__handled__".into(),
                permanent: false,
                retry_hint_ms: None,
                details: None,
            });
        }

        Request::BuildImage(req) => Ok(serde_json::to_value(BuildImageResponse {
            image_id: format!("img-{}", req.name),
            family_id: None,
            replicated_to: req.replicate_to_regions.clone(),
            size_gib: Some(8),
        })
        .unwrap()),

        Request::WaitOperation(req) => Ok(serde_json::to_value(WaitOperationResponse {
            done: true,
            percent_complete: Some(100.0),
            state: WaitOperationState::Succeeded,
            result: Some(json!({"operation_handle": req.operation_handle, "vm_id":"vm-noop-1"})),
            error: None,
        })
        .unwrap()),
    }
}

fn write_response_ok(value: Value) -> ExitCode {
    let resp = Response::ok(value);
    print_response(&resp);
    ExitCode::SUCCESS
}

fn write_envelope_error(err: Error, request_id: Option<String>) -> ExitCode {
    // Special sentinel: the watch_events handler already wrote events
    // directly to stdout and we should exit 0 without an envelope.
    if err.message == "__handled__" {
        return ExitCode::SUCCESS;
    }
    let permanent = err.permanent;
    let code = err.code;
    let resp = Response::err_with(request_id, err);
    print_response(&resp);
    ExitCode::from(code.exit_code(permanent) as u8)
}

fn write_protocol_error(msg: String) -> ExitCode {
    write_envelope_error(
        Error {
            code: ErrorCode::ProtocolError,
            message: msg,
            permanent: true,
            retry_hint_ms: None,
            details: None,
        },
        None,
    )
}

fn print_response(resp: &Response) {
    let s = serde_json::to_string(resp).unwrap();
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{s}");
}
