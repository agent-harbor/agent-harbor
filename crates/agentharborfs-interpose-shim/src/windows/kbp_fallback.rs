// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-file fallback to the mounted AgentHarborFS volume (KBP) when
//! `fd_open` declines forwarding with `FORWARDING_UNAVAILABLE`.
//!
//! ## What this implements
//!
//! `specs/AgentHarborFS/AgentHarborFS-Core.md`
//! § "Interpose / FD forwarding control-plane" specifies the copy-up
//! ladder as **clone → bounded copy → decline**, and then:
//!
//! > **Per-file fallback (KBP only, never real syscalls)**: When
//! > forwarding is declined for **one particular file** … the shim falls
//! > back to the **mounted AgentHarborFS volume (KBP)** for that file
//! > (see `AgentHarborFS-Core-Testing.md` T8).
//!
//! T8 is the acceptance test: *"Interpose open on big file where no
//! reflink exists → `FORWARDING_UNAVAILABLE`; same app can still open
//! via mount and read."*
//!
//! ## How the mount is reached — and why that is not a real syscall
//!
//! On Windows the KBP mount is reached **without respelling the path**.
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8
//! installs a per-process DOS device map on the sandboxed child that
//! points the workspace's drive letter at the AgentHarborFS branch root
//! in NT-object form. With that map live, the *original* Win32 path
//! (`D:\ws\big.bin`) resolves through `\??\D:` → the WinFsp volume's
//! branch — i.e. into AgentHarborFS, never onto the host workspace.
//!
//! So "call the unhooked `CreateFileW` on the same path" and "open via
//! the mount" are the **same operation** in a §5.8 session. That is what
//! makes this fallback legal under `AgentHarborFS.md`'s hard invariant
//! that the shim must *never* fall back to real (unhooked) syscalls: the
//! call is unhooked, but the *namespace* it resolves in is AgentHarborFS's,
//! not the host's.
//!
//! ## …which makes the gate the whole security property
//!
//! If the device map is **not** installed, that same call reaches the
//! host workspace directly and the sandbox has been escaped. This module
//! therefore fails **closed**, and does so on evidence rather than on a
//! promise:
//!
//! 1. The launcher must set `AGENTHARBORFS_INTERPOSE_KBP_DEVICE` to the
//!    NT target it redirected the workspace drive to, and
//!    `AGENTHARBORFS_INTERPOSE_KBP_DRIVE` to that drive (`"D:"`). It
//!    sets these **only** when it actually installed the overlay device
//!    map covering the workspace's drive.
//! 2. Before the first fallback, this module calls
//!    [`QueryDosDeviceW`] on that drive — which resolves `\??\<name>`
//!    against the **calling process's own device map** — and requires
//!    the answer to match. A child whose map was not installed (or was
//!    torn down) sees the host volume, the match fails, and the fallback
//!    is refused.
//!
//! Point 2 is the load-bearing half: it is a positive, in-child
//! observation that the redirect is live, not an inherited assumption.
//!
//! [`QueryDosDeviceW`]: https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-querydosdevicew

use std::sync::OnceLock;

use agentharborfs_proto::FORWARDING_UNAVAILABLE_ERRNO;
use agentharborfs_proto::messages::Response;

/// Env var carrying the NT target the launcher redirected the workspace
/// drive to (e.g. `\Device\Volume{…}\branches\<id>`).
pub const ENV_KBP_DEVICE: &str = "AGENTHARBORFS_INTERPOSE_KBP_DEVICE";
/// Env var carrying the DOS drive that was redirected (e.g. `D:`).
pub const ENV_KBP_DRIVE: &str = "AGENTHARBORFS_INTERPOSE_KBP_DRIVE";

/// `true` when `resp` is the daemon's `FORWARDING_UNAVAILABLE` decline.
///
/// Deliberately keyed on the wire errno rather than on a message string:
/// the errno is the contract (`agentharborfs_proto::
/// FORWARDING_UNAVAILABLE_ERRNO`), the message is diagnostics.
pub fn is_forwarding_declined(resp: &Response) -> bool {
    match resp {
        Response::Error(err) => err.code == Some(FORWARDING_UNAVAILABLE_ERRNO),
        _ => false,
    }
}

/// `true` when this process can safely satisfy a declined open through
/// the KBP mount, i.e. when the §5.8 device map is verifiably live.
///
/// Evaluated once and cached: `QueryDosDeviceW` is cheap but a per-open
/// syscall on a fallback path is still avoidable, and the per-process
/// device map cannot change under us — it is installed on the suspended
/// child before its first instruction and is a property of the process's
/// `DeviceMap` for its lifetime.
pub fn kbp_fallback_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(evaluate_kbp_fallback_availability)
}

fn evaluate_kbp_fallback_availability() -> bool {
    use super::log::{Outcome, log_hook_str};

    let (Ok(expected), Ok(drive)) = (std::env::var(ENV_KBP_DEVICE), std::env::var(ENV_KBP_DRIVE))
    else {
        // The launcher did not install a device map covering the
        // workspace's drive (or this is not an interpose session with
        // one). Nothing to verify; the fallback stays unavailable.
        log_hook_str("kbp_fallback", None, None, "gate:no-kbp-env", Outcome::Ok);
        return false;
    };
    if expected.is_empty() || drive.is_empty() {
        log_hook_str(
            "kbp_fallback",
            None,
            None,
            "gate:empty-kbp-env",
            Outcome::Ok,
        );
        return false;
    }
    let Some(actual) = query_dos_device(&drive) else {
        log_hook_str(
            "kbp_fallback",
            Some(&drive),
            None,
            "gate:querydosdevice-failed",
            Outcome::Ok,
        );
        return false;
    };
    // The launcher spells the target in `\Device\…` form (see
    // `nt_device_target_for_win32_path`); `QueryDosDeviceW` returns the
    // same namespace. Compare case-insensitively — NT object names are
    // case-insensitive by default.
    //
    // **Exact equality, deliberately.** A prefix match would also
    // "prove" that the drive resolves somewhere inside the AgentHarborFS
    // volume, but that is not the property needed: the fallback re-issues
    // the caller's own path, so the drive must resolve to *this session's
    // branch root* and nothing else. Accepting a prefix would accept a
    // different session's branch — or the volume root, where the
    // workspace subtree is not CoW-isolated at all.
    //
    // The two outcomes, as observed on this project's host:
    //   live:     `\Device\Volume{…}\branches\ac01f66500000000`
    //   mismatch: `\Device\HarddiskVolume7` — the HOST volume, seen by a
    //             grandchild spawned through MSYS2 bash before
    //             `AGENTHARBORFS_DEVICE_MAP_DIRECTORY` was added to
    //             `process_hooks::PROPAGATED_ENV_VARS` (MSYS2 builds a
    //             child's environment itself and dropped it, so the
    //             child never bound the §5.8 device map). That class is
    //             now covered, but any process that fails to bind — a
    //             bind error, a shim-less process — lands here, and this
    //             gate exists to refuse exactly that case.
    let matches = actual.eq_ignore_ascii_case(&expected);
    // Log the decision either way. A refusal is the fail-closed branch,
    // and diagnosing it from the outside is otherwise impossible: the
    // per-process device map is not observable from another process.
    log_hook_str(
        "kbp_fallback",
        Some(&drive),
        Some(&format!("expected={expected} actual={actual}")),
        if matches {
            "gate:device-map-live"
        } else {
            "gate:device-map-mismatch"
        },
        Outcome::Ok,
    );
    matches
}

/// `QueryDosDeviceW(<name>)`, resolved against **this** process's device
/// map. Returns the first (primary) target name, or `None` on failure.
fn query_dos_device(name: &str) -> Option<String> {
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryDosDeviceW(lpDeviceName: *const u16, lpTargetPath: *mut u16, ucchMax: u32) -> u32;
    }

    // Strip any trailing separator: `QueryDosDeviceW` wants `"D:"`, not
    // `"D:\"` — the latter returns ERROR_FILE_NOT_FOUND, which would
    // silently disable the fallback for a cosmetic reason.
    let name = name.trim_end_matches(['\\', '/']);
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    // `QueryDosDeviceW` writes a NUL-separated, double-NUL-terminated
    // list when a name has multiple targets. 1024 UTF-16 units is ample
    // for a device path; on overflow we simply report "unknown" and fail
    // closed rather than growing the buffer, because a device path that
    // long is not something this gate should be silently accepting.
    let mut buf = vec![0u16; 1024];
    let len = unsafe { QueryDosDeviceW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        return None;
    }
    // Take the first NUL-terminated string in the returned list.
    let first_len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(std::ffi::OsString::from_wide(&buf[..first_len]).to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentharborfs_proto::messages::{ErrorResponse, Response};

    fn err(code: Option<u32>) -> Response {
        Response::Error(ErrorResponse {
            error: b"x".to_vec(),
            code,
        })
    }

    #[test]
    fn only_the_forwarding_unavailable_errno_counts_as_a_decline() {
        assert!(is_forwarding_declined(&err(Some(
            FORWARDING_UNAVAILABLE_ERRNO
        ))));
        // EIO must NOT be read as a decline: that is exactly the
        // conflation that made a >max_copy_bytes open a hard error and
        // would, in the other direction, turn a genuine I/O failure into
        // a silent mount fallback.
        assert!(!is_forwarding_declined(&err(Some(5))));
        assert!(!is_forwarding_declined(&err(Some(2))));
        assert!(!is_forwarding_declined(&err(None)));
    }
}
