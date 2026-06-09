// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contract-test battery. Spawns an adapter binary, sends one
//! canonical request per op, validates the response shape, and
//! returns a per-op pass/fail report. Used by `ah-cloud-adapter-noop`
//! integration tests today, and by every concrete adapter integration
//! suite from CV16 onward.
//!
//! The battery is deliberately blocking + single-process so it works
//! anywhere `std::process::Command` works (CI, Incus, dev laptops).
//! No tokio dependency.

use crate::console::GetConsoleResponse;
use crate::error::Error;
use crate::lifecycle::{
    AttachDiskResponse, DestroyResponse, ListResponse, WaitOperationResponse, WaitOperationState,
};
use crate::provision::{ProvisionResponseAsync, ProvisionResponseSync};
use crate::restore::RestoreResponse;
use crate::snapshot::{SnapshotVmResponse, SnapshotVolumeResponse};
use crate::version::{ProbeResponse, VersionResponse};
use crate::watch::Event;
use crate::{
    auth, capabilities, console, image, lifecycle as lc, locality, provision, restore, snapshot,
    version, watch, Request, Response, ResponseBody, PROTOCOL_VERSION,
};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Per-op outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct OpReport {
    pub op: String,
    pub passed: bool,
    pub detail: String,
}

/// Battery report covering every canonical op.
#[derive(Debug, Clone, PartialEq)]
pub struct ContractTestReport {
    pub adapter_binary: PathBuf,
    pub ops: Vec<OpReport>,
}

impl ContractTestReport {
    pub fn all_passed(&self) -> bool {
        !self.ops.is_empty() && self.ops.iter().all(|o| o.passed)
    }

    /// Names of ops that failed; empty when [`Self::all_passed`] is true.
    pub fn failed_ops(&self) -> Vec<String> {
        self.ops
            .iter()
            .filter(|o| !o.passed)
            .map(|o| o.op.clone())
            .collect()
    }

    pub fn into_panic_on_failure(self) {
        if !self.all_passed() {
            let failed = self.failed_ops();
            let details: Vec<String> = self
                .ops
                .iter()
                .filter(|o| !o.passed)
                .map(|o| format!("  - {}: {}", o.op, o.detail))
                .collect();
            panic!(
                "contract battery failed for {} op(s) ({:?}):\n{}",
                failed.len(),
                failed,
                details.join("\n")
            );
        }
    }
}

/// Run the full contract battery against the given adapter binary.
///
/// Every op in [`Request::canonical_op_names`] is exercised at least
/// once. `watch_events` is exercised by writing a request, reading at
/// most one event (or `StreamEnd`), then dropping stdin to signal EOF.
pub fn contract_test_battery(adapter_binary: &Path) -> ContractTestReport {
    let mut ops: Vec<OpReport> = Vec::new();

    ops.push(run_simple_op(
        adapter_binary,
        "version",
        Request::Version(version::VersionRequest::default()),
        validate_version,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "probe",
        Request::Probe(version::ProbeRequest::default()),
        validate_probe,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "provision",
        Request::Provision(Box::new(provision::ProvisionRequest::sample())),
        validate_provision,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "destroy",
        Request::Destroy(lifecycle::sample_destroy()),
        validate_destroy,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "list",
        Request::List(lc::ListRequest::default()),
        validate_list,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "attach_disk",
        Request::AttachDisk(lc::AttachDiskRequest::sample()),
        validate_attach_disk,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "snapshot_volume",
        Request::SnapshotVolume(snapshot::SnapshotVolumeRequest::sample()),
        validate_snapshot_volume,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "snapshot_vm",
        Request::SnapshotVm(snapshot::SnapshotVmRequest::sample()),
        validate_snapshot_vm,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "restore",
        Request::Restore(restore::RestoreRequest::sample()),
        validate_restore,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "get_console",
        Request::GetConsole(console::GetConsoleRequest::sample()),
        validate_get_console,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "build_image",
        Request::BuildImage(image::BuildImageRequest::sample()),
        validate_build_image,
    ));

    ops.push(run_simple_op(
        adapter_binary,
        "wait_operation",
        Request::WaitOperation(lc::WaitOperationRequest::sample()),
        validate_wait_operation,
    ));

    // `watch_events` is the streaming op. We run it specially:
    // send a request, read the first line, then close stdin and wait
    // for the adapter to exit cleanly.
    ops.push(run_watch_events(adapter_binary));

    // Additional negative tests at the protocol-envelope level.
    ops.push(run_unknown_op(adapter_binary));

    ContractTestReport {
        adapter_binary: adapter_binary.to_path_buf(),
        ops,
    }
}

fn run_simple_op<F>(
    adapter_binary: &Path,
    op: &str,
    request: Request,
    validate: F,
) -> OpReport
where
    F: FnOnce(&Value) -> Result<(), String>,
{
    let payload = match serde_json::to_string(&request) {
        Ok(s) => s,
        Err(e) => {
            return OpReport {
                op: op.into(),
                passed: false,
                detail: format!("could not serialise request: {e}"),
            }
        }
    };

    match invoke_once(adapter_binary, &payload, Duration::from_secs(5)) {
        Ok(stdout) => match parse_response(&stdout) {
            Ok(resp) => {
                if resp.protocol_version != PROTOCOL_VERSION {
                    return OpReport {
                        op: op.into(),
                        passed: false,
                        detail: format!(
                            "protocol_version mismatch: expected {PROTOCOL_VERSION}, got {}",
                            resp.protocol_version
                        ),
                    };
                }
                match resp.body {
                    ResponseBody::Ok { result } => match validate(&result) {
                        Ok(()) => OpReport {
                            op: op.into(),
                            passed: true,
                            detail: "ok".into(),
                        },
                        Err(why) => OpReport {
                            op: op.into(),
                            passed: false,
                            detail: format!("response payload invalid: {why}"),
                        },
                    },
                    ResponseBody::Err { error } => OpReport {
                        op: op.into(),
                        passed: false,
                        detail: format!("adapter returned error: {error:?}"),
                    },
                }
            }
            Err(e) => OpReport {
                op: op.into(),
                passed: false,
                detail: format!("could not parse response: {e}; raw stdout: {stdout:?}"),
            },
        },
        Err(e) => OpReport {
            op: op.into(),
            passed: false,
            detail: format!("adapter invocation failed: {e}"),
        },
    }
}

fn run_watch_events(adapter_binary: &Path) -> OpReport {
    let req = Request::WatchEvents(watch::WatchEventsRequest::default());
    let payload = match serde_json::to_string(&req) {
        Ok(s) => s,
        Err(e) => {
            return OpReport {
                op: "watch_events".into(),
                passed: false,
                detail: format!("serialise: {e}"),
            }
        }
    };

    let mut child = match Command::new(adapter_binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return OpReport {
                op: "watch_events".into(),
                passed: false,
                detail: format!("spawn: {e}"),
            }
        }
    };

    if let Some(stdin) = child.stdin.as_mut() {
        if let Err(e) = writeln!(stdin, "{payload}") {
            return OpReport {
                op: "watch_events".into(),
                passed: false,
                detail: format!("write request: {e}"),
            };
        }
    }
    drop(child.stdin.take());

    let mut stdout_buf = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        if let Err(e) = stdout.read_to_string(&mut stdout_buf) {
            return OpReport {
                op: "watch_events".into(),
                passed: false,
                detail: format!("read stdout: {e}"),
            };
        }
    }
    match child.wait() {
        Ok(status) if status.success() => {}
        Ok(status) => {
            return OpReport {
                op: "watch_events".into(),
                passed: false,
                detail: format!("non-zero exit: {status:?}; stdout: {stdout_buf:?}"),
            }
        }
        Err(e) => {
            return OpReport {
                op: "watch_events".into(),
                passed: false,
                detail: format!("wait: {e}"),
            }
        }
    }

    // Find at least one event ending with kind=stream_end.
    let mut saw_stream_end = false;
    for line in stdout_buf.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Event>(line) {
            Ok(ev) => {
                if matches!(ev.kind, watch::EventKind::StreamEnd) {
                    saw_stream_end = true;
                }
            }
            Err(e) => {
                return OpReport {
                    op: "watch_events".into(),
                    passed: false,
                    detail: format!("non-event line on stdout: {line:?} ({e})"),
                };
            }
        }
    }

    if saw_stream_end {
        OpReport {
            op: "watch_events".into(),
            passed: true,
            detail: "stream closed with stream_end".into(),
        }
    } else {
        OpReport {
            op: "watch_events".into(),
            passed: false,
            detail: format!(
                "adapter exited without StreamEnd event; stdout: {stdout_buf:?}"
            ),
        }
    }
}

fn run_unknown_op(adapter_binary: &Path) -> OpReport {
    let bad = r#"{"op":"defenestrate","protocol_version":1}"#;
    match invoke_once(adapter_binary, bad, Duration::from_secs(5)) {
        Ok(stdout) => match parse_response(&stdout) {
            Ok(resp) => match resp.body {
                ResponseBody::Err { error } => {
                    if matches!(
                        error.code,
                        crate::error::ErrorCode::ProtocolError
                            | crate::error::ErrorCode::ProtocolVersionUnsupported
                    ) {
                        OpReport {
                            op: "negative:unknown_op".into(),
                            passed: true,
                            detail: format!("got expected error code {:?}", error.code),
                        }
                    } else {
                        OpReport {
                            op: "negative:unknown_op".into(),
                            passed: false,
                            detail: format!(
                                "unknown op should yield protocol_error; got {:?}",
                                error.code
                            ),
                        }
                    }
                }
                ResponseBody::Ok { .. } => OpReport {
                    op: "negative:unknown_op".into(),
                    passed: false,
                    detail: "adapter accepted an unknown op".into(),
                },
            },
            Err(e) => OpReport {
                op: "negative:unknown_op".into(),
                passed: false,
                detail: format!("could not parse response: {e}; raw: {stdout:?}"),
            },
        },
        Err(e) => OpReport {
            op: "negative:unknown_op".into(),
            passed: false,
            detail: format!("invocation failed: {e}"),
        },
    }
}

fn invoke_once(
    adapter_binary: &Path,
    payload: &str,
    timeout: Duration,
) -> Result<String, String> {
    let mut child = Command::new(adapter_binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;

    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(payload.as_bytes())
            .map_err(|e| format!("write: {e}"))?;
    }
    drop(child.stdin.take());

    // Crude polling wait — battery is for tiny in-memory adapters.
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    return Err(format!("adapter exceeded {timeout:?}"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("try_wait: {e}")),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("wait_with_output: {e}"))?;
    String::from_utf8(out.stdout).map_err(|e| format!("non-utf8 stdout: {e}"))
}

fn parse_response(stdout: &str) -> Result<Response, String> {
    serde_json::from_str(stdout.trim()).map_err(|e| e.to_string())
}

// ---------------- validators ----------------

fn validate_version(value: &Value) -> Result<(), String> {
    let r: VersionResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode VersionResponse: {e}"))?;
    if !r.supported_protocol_versions.contains(&PROTOCOL_VERSION) {
        return Err(format!(
            "supported_protocol_versions {:?} must contain {PROTOCOL_VERSION}",
            r.supported_protocol_versions
        ));
    }
    if r.adapter_name.is_empty() {
        return Err("adapter_name empty".into());
    }
    Ok(())
}

fn validate_probe(value: &Value) -> Result<(), String> {
    let _: ProbeResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode ProbeResponse: {e}"))?;
    Ok(())
}

fn validate_provision(value: &Value) -> Result<(), String> {
    // Either sync (vm_id present) or async (operation_handle present).
    if value.get("vm_id").is_some() {
        let r: ProvisionResponseSync = serde_json::from_value(value.clone())
            .map_err(|e| format!("decode ProvisionResponseSync: {e}"))?;
        if r.vm_id.is_empty() {
            return Err("vm_id empty".into());
        }
        Ok(())
    } else if value.get("operation_handle").is_some() {
        let _: ProvisionResponseAsync = serde_json::from_value(value.clone())
            .map_err(|e| format!("decode ProvisionResponseAsync: {e}"))?;
        Ok(())
    } else {
        Err("provision response has neither vm_id nor operation_handle".into())
    }
}

fn validate_destroy(value: &Value) -> Result<(), String> {
    let r: DestroyResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode DestroyResponse: {e}"))?;
    if r.destroyed_at.is_empty() {
        return Err("destroyed_at empty".into());
    }
    Ok(())
}

fn validate_list(value: &Value) -> Result<(), String> {
    let _: ListResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode ListResponse: {e}"))?;
    Ok(())
}

fn validate_attach_disk(value: &Value) -> Result<(), String> {
    let r: AttachDiskResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode AttachDiskResponse: {e}"))?;
    if r.disk_handle.is_empty() {
        return Err("disk_handle empty".into());
    }
    Ok(())
}

fn validate_snapshot_volume(value: &Value) -> Result<(), String> {
    let _: SnapshotVolumeResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode SnapshotVolumeResponse: {e}"))?;
    Ok(())
}

fn validate_snapshot_vm(value: &Value) -> Result<(), String> {
    let _: SnapshotVmResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode SnapshotVmResponse: {e}"))?;
    Ok(())
}

fn validate_restore(value: &Value) -> Result<(), String> {
    let _: RestoreResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode RestoreResponse: {e}"))?;
    Ok(())
}

fn validate_get_console(value: &Value) -> Result<(), String> {
    let r: GetConsoleResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode GetConsoleResponse: {e}"))?;
    if !r.has_any_artifact() {
        return Err("get_console returned no artifacts".into());
    }
    Ok(())
}

fn validate_build_image(value: &Value) -> Result<(), String> {
    let r: crate::image::BuildImageResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode BuildImageResponse: {e}"))?;
    if r.image_id.is_empty() {
        return Err("image_id empty".into());
    }
    Ok(())
}

fn validate_wait_operation(value: &Value) -> Result<(), String> {
    let r: WaitOperationResponse = serde_json::from_value(value.clone())
        .map_err(|e| format!("decode WaitOperationResponse: {e}"))?;
    if r.done {
        match r.state {
            WaitOperationState::Succeeded
            | WaitOperationState::Failed
            | WaitOperationState::Cancelled => Ok(()),
            other => Err(format!("done=true but state={:?}", other)),
        }
    } else {
        match r.state {
            WaitOperationState::Pending | WaitOperationState::Running => Ok(()),
            other => Err(format!("done=false but state={:?}", other)),
        }
    }
}

// Silence "unused import" if the validators ever get split.
#[allow(dead_code)]
fn _unused_refs() {
    let _: Option<auth::Auth> = None;
    let _: Option<capabilities::Capabilities> = None;
    let _: Option<locality::Locality> = None;
    let _: Option<Error> = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_all_passed_empty_is_false() {
        let r = ContractTestReport {
            adapter_binary: PathBuf::from("/nonexistent"),
            ops: vec![],
        };
        assert!(!r.all_passed());
    }

    #[test]
    fn report_failed_ops_filters() {
        let r = ContractTestReport {
            adapter_binary: PathBuf::from("/nonexistent"),
            ops: vec![
                OpReport {
                    op: "a".into(),
                    passed: true,
                    detail: "ok".into(),
                },
                OpReport {
                    op: "b".into(),
                    passed: false,
                    detail: "boom".into(),
                },
            ],
        };
        assert_eq!(r.failed_ops(), vec!["b".to_string()]);
    }

    #[test]
    fn battery_against_missing_binary_returns_failures() {
        let report = contract_test_battery(Path::new("/nonexistent/ah-cloud-noop-DOESNOTEXIST"));
        // Battery itself must not panic; every op should fail with a
        // "spawn: …" message.
        assert!(!report.all_passed());
        assert!(report.ops.iter().any(|o| o.detail.contains("spawn")));
    }
}

// Helpers re-exported in the public module namespace for tests.
mod lifecycle {
    pub use super::lc::DestroyRequest;
    pub fn sample_destroy() -> DestroyRequest {
        DestroyRequest::sample()
    }
}
