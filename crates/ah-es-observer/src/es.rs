// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EndpointSecurity client layer (macOS only).
//!
//! Wraps the C shim (`csrc/es_shim.c`, built + linked against
//! `libEndpointSecurity` by `build.rs`): create an ES client, subscribe to
//! `ES_EVENT_TYPE_AUTH_EXEC`, and answer each request with `ES_AUTH_RESULT_ALLOW`
//! / `ES_AUTH_RESULT_DENY` from the reused allowlist seam ([`crate::authorize`]).
//!
//! The `es_new_client()` result is surfaced as a distinct [`EsError`] so the
//! daemon can print the exact missing prerequisite (root / entitlement / Full
//! Disk Access), per the milestone.

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};

unsafe extern "C" {
    /// Defined in `csrc/es_shim.c`. Returns the raw `es_new_client_result_t`
    /// (0 = SUCCESS, on which it blocks forever) or a non-zero failure code.
    fn ah_es_observer_run() -> c_int;
}

/// The `es_new_client_result_t` failure this host produced, decoded from the raw
/// code the C shim returned.
///
/// Values match `EndpointSecurity/ESTypes.h`'s `es_new_client_result_t` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EsError {
    /// `ES_NEW_CLIENT_RESULT_ERR_INVALID_ARGUMENT` (1).
    InvalidArgument,
    /// `ES_NEW_CLIENT_RESULT_ERR_INTERNAL` (2) — also surfaced when
    /// `es_subscribe` fails after a successful `es_new_client`.
    Internal,
    /// `ES_NEW_CLIENT_RESULT_ERR_NOT_ENTITLED` (3) — the process lacks the
    /// `com.apple.developer.endpoint-security.client` entitlement in its
    /// signature, or SIP is on and no provisioning profile vouches for it.
    NotEntitled,
    /// `ES_NEW_CLIENT_RESULT_ERR_NOT_PERMITTED` (4) — Full Disk Access not
    /// granted (TCC).
    NotPermitted,
    /// `ES_NEW_CLIENT_RESULT_ERR_NOT_PRIVILEGED` (5) — not running as root.
    NotPrivileged,
    /// `ES_NEW_CLIENT_RESULT_ERR_TOO_MANY_CLIENTS` (6).
    TooManyClients,
    /// A code the SDK did not define at build time.
    Unknown(i32),
}

impl EsError {
    fn from_code(code: i32) -> Self {
        match code {
            1 => EsError::InvalidArgument,
            2 => EsError::Internal,
            3 => EsError::NotEntitled,
            4 => EsError::NotPermitted,
            5 => EsError::NotPrivileged,
            6 => EsError::TooManyClients,
            other => EsError::Unknown(other),
        }
    }

    /// A human-facing explanation naming the concrete prerequisite to fix, per
    /// the Tier-3 SIP-off dev recipe.
    #[must_use]
    pub fn remediation(self) -> &'static str {
        match self {
            EsError::NotPrivileged => "must run as root (re-run under sudo)",
            EsError::NotEntitled => {
                "SIP/entitlement: embed com.apple.developer.endpoint-security.client via \
                 `codesign --sign - --entitlements` and run on a SIP-disabled host"
            }
            EsError::NotPermitted => {
                "grant Full Disk Access to this binary (or its launching terminal) in \
                 System Settings → Privacy & Security → Full Disk Access"
            }
            EsError::TooManyClients => "too many ES clients are already registered",
            EsError::InvalidArgument => "es_new_client rejected the arguments (internal)",
            EsError::Internal => "EndpointSecurity internal error (es_new_client/es_subscribe)",
            EsError::Unknown(_) => "unrecognized es_new_client result code",
        }
    }
}

impl std::fmt::Display for EsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "es_new_client failed: {:?} — {}",
            self,
            self.remediation()
        )
    }
}

impl std::error::Error for EsError {}

/// Run the ES observer: create the client, subscribe to `AUTH_EXEC`, and service
/// auth requests forever.
///
/// On success this never returns (it blocks in the dispatch run loop). It only
/// returns `Err(EsError)` when `es_new_client` / `es_subscribe` fail — which is
/// the expected outcome on a SIP-ON host (typically [`EsError::NotEntitled`] or,
/// if not root, [`EsError::NotPrivileged`]).
///
/// # Safety-adjacent gate
/// This connects to the live EndpointSecurity subsystem. It cannot succeed on a
/// SIP-enabled host without an Apple-granted provisioning profile; the live path
/// is proven only in the SIP-off M4 guest (see the milestones file).
pub fn run() -> Result<std::convert::Infallible, EsError> {
    let code = unsafe { ah_es_observer_run() };
    // SUCCESS (0) never returns from the C side; any return here is a failure.
    Err(EsError::from_code(code))
}

/// FFI entry the C shim calls per `AUTH_EXEC`: decode the path + argv and return
/// 1 (ALLOW) / 0 (DENY) from the reused allowlist seam.
///
/// # Safety
/// `path` must be a valid NUL-terminated C string; `argv` must point to `argc`
/// valid NUL-terminated C strings. The C shim (`ah_es_handle`) guarantees this.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ah_es_authorize_ffi(
    path: *const c_char,
    argc: usize,
    argv: *const *const c_char,
) -> c_int {
    if path.is_null() {
        return 0; // no path ⇒ deny (cannot describe the exec)
    }
    let exec_path = match unsafe { CStr::from_ptr(path) }.to_str() {
        Ok(s) => s.to_string(),
        Err(_) => return 0,
    };

    let mut args: Vec<String> = Vec::with_capacity(argc);
    if !argv.is_null() {
        for i in 0..argc {
            let p = unsafe { *argv.add(i) };
            if p.is_null() {
                break;
            }
            match unsafe { CStr::from_ptr(p) }.to_str() {
                Ok(s) => args.push(s.to_string()),
                Err(_) => return 0,
            }
        }
    }

    if crate::authorize(&exec_path, &args).is_allow() {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_map_to_distinct_reasons() {
        assert_eq!(EsError::from_code(5), EsError::NotPrivileged);
        assert_eq!(EsError::from_code(3), EsError::NotEntitled);
        assert_eq!(EsError::from_code(4), EsError::NotPermitted);
        assert!(EsError::from_code(5).remediation().contains("root"));
        assert!(EsError::from_code(3).remediation().contains("entitlement"));
        assert!(EsError::from_code(4).remediation().contains("Full Disk Access"));
        assert!(matches!(EsError::from_code(99), EsError::Unknown(99)));
    }

    /// The FFI callback denies a NULL path without dereferencing it.
    #[test]
    fn ffi_null_path_denies() {
        let r = unsafe { ah_es_authorize_ffi(std::ptr::null(), 0, std::ptr::null()) };
        assert_eq!(r, 0);
    }

    /// The FFI callback, with no allowlist socket in the environment, ALLOWs
    /// (allow-all mode) — exercising the C→Rust boundary end to end.
    #[test]
    fn ffi_allows_when_allowlist_mode_off() {
        // Ensure the allowlist socket is not set for this test.
        let saved = std::env::var(crate::ALLOWLIST_SOCKET_ENV).ok();
        unsafe { std::env::remove_var(crate::ALLOWLIST_SOCKET_ENV) };

        let path = std::ffi::CString::new("/bin/echo").unwrap();
        let a0 = std::ffi::CString::new("echo").unwrap();
        let a1 = std::ffi::CString::new("hi").unwrap();
        let argv: [*const c_char; 2] = [a0.as_ptr(), a1.as_ptr()];
        let r = unsafe { ah_es_authorize_ffi(path.as_ptr(), 2, argv.as_ptr()) };
        assert_eq!(r, 1);

        if let Some(v) = saved {
            unsafe { std::env::set_var(crate::ALLOWLIST_SOCKET_ENV, v) };
        }
    }
}
