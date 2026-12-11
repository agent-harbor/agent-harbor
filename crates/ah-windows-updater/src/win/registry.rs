// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry values the helper reads: `DISABLE_AUTOUPDATER` in the user
//! and machine environments, and the machine's native architecture.

use super::util::{from_wide, wide};
use crate::constants::DISABLE_VARIABLE;
use crate::disable::Source;
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    RegGetValueW,
};

/// The machine environment's key: what a new session's environment is
/// built from, and where `PROCESSOR_ARCHITECTURE` gives the native
/// architecture (not the process's own, which an x64 process under
/// emulation on arm64 sees as AMD64).
const MACHINE_ENVIRONMENT: &str =
    "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
const USER_ENVIRONMENT: &str = "Environment";

/// A string value (`REG_SZ` or, unexpanded, `REG_EXPAND_SZ`), or `None`
/// when it is absent or unreadable.
/// <https://learn.microsoft.com/windows/win32/api/winreg/nf-winreg-reggetvaluew>
fn read_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let subkey = wide(subkey);
    let value = wide(value);
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut buf: Vec<u16> = vec![0; 256];
    for _ in 0..4 {
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: valid strings; the buffer holds `bytes` bytes.
        let rc = unsafe {
            RegGetValueW(
                root,
                subkey.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match rc {
            ERROR_SUCCESS => return Some(from_wide(&buf[..(bytes as usize / 2).min(buf.len())])),
            ERROR_MORE_DATA => buf = vec![0; bytes as usize / 2 + 2],
            _ => return None,
        }
    }
    None
}

/// `DISABLE_AUTOUPDATER` in the process, user and machine environments, in
/// that order. The registry is read at every call, so a value set by policy
/// counts without logging off.
pub fn disable_values() -> Vec<(Source, Option<String>)> {
    vec![
        (
            Source::Process,
            std::env::var_os(DISABLE_VARIABLE).map(|v| v.to_string_lossy().into_owned()),
        ),
        (
            Source::User,
            read_string(HKEY_CURRENT_USER, USER_ENVIRONMENT, DISABLE_VARIABLE),
        ),
        (
            Source::Machine,
            read_string(HKEY_LOCAL_MACHINE, MACHINE_ENVIRONMENT, DISABLE_VARIABLE),
        ),
    ]
}

/// The machine's `PROCESSOR_ARCHITECTURE` (install.ps1's
/// `Get-AhNativeArchitecture`).
pub fn native_architecture() -> String {
    read_string(
        HKEY_LOCAL_MACHINE,
        MACHINE_ENVIRONMENT,
        "PROCESSOR_ARCHITECTURE",
    )
    .unwrap_or_default()
}
