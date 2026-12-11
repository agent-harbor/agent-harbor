// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Windows back-end (`specs/UI-Introspection-and-Steering-Broker.md`
//! § Client Attention Reports, the ah-background bullet):
//!
//! - The lock is the session's `SessionFlags` from
//!   `WTSQuerySessionInformationW` with `WTSSessionInfoEx`
//!   (<https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/ns-wtsapi32-wtsinfoex_level1_w>):
//!   `WTS_SESSIONSTATE_LOCK` or `WTS_SESSIONSTATE_UNLOCK`, and unknown for
//!   `WTS_SESSIONSTATE_UNKNOWN` or a failed query.
//! - The idle time is `GetLastInputInfo` against `GetTickCount`
//!   (<https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getlastinputinfo>),
//!   the input of the calling process's session.
//! - The session id is the process's (`ProcessIdToSessionId`).
//!
//! Windows announces session changes as `WM_WTSSESSION_CHANGE` messages to a
//! registered window; the state is polled every second instead
//! ([`crate::poll_changes`]), which meets the spec's "within 1 s" without a
//! hidden window and its message loop.

use crate::{OsAttention, OsAttentionError, OsAttentionState, poll_changes};
use futures::stream::BoxStream;
use std::time::Duration;
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTSFreeMemory, WTSINFOEXW,
    WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

/// `WTS_SESSIONSTATE_LOCK` and `WTS_SESSIONSTATE_UNLOCK`, as `SessionFlags`
/// carries them.
const SESSION_LOCKED: i32 = 0;
const SESSION_UNLOCKED: i32 = 1;

/// The calling process's session id.
fn session_id() -> Option<u32> {
    let mut id = 0u32;
    // SAFETY: `id` is a valid out pointer for the duration of the call.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) };
    (ok != 0).then_some(id)
}

fn locked(session: u32) -> Option<bool> {
    let mut buffer: *mut u16 = std::ptr::null_mut();
    let mut bytes = 0u32;
    // SAFETY: both out pointers are valid; on success the buffer is a
    // WTSINFOEXW the system allocated, freed below with WTSFreeMemory.
    let ok = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    if ok == 0 || buffer.is_null() {
        return None;
    }
    let flags = if usize::try_from(bytes).is_ok_and(|n| n >= std::mem::size_of::<WTSINFOEXW>()) {
        // SAFETY: the buffer holds at least one WTSINFOEXW.
        let info = unsafe { &*(buffer.cast::<WTSINFOEXW>()) };
        if info.Level == 1 {
            // SAFETY: Level 1 says the level-1 member is the one written.
            Some(unsafe { info.Data.WTSInfoExLevel1.SessionFlags })
        } else {
            None
        }
    } else {
        None
    };
    // SAFETY: `buffer` came from WTSQuerySessionInformationW and is freed once.
    unsafe { WTSFreeMemory(buffer.cast()) };
    match flags {
        Some(SESSION_LOCKED) => Some(true),
        Some(SESSION_UNLOCKED) => Some(false),
        _ => None,
    }
}

fn idle_secs() -> Option<u64> {
    let mut info = LASTINPUTINFO {
        cbSize: u32::try_from(std::mem::size_of::<LASTINPUTINFO>()).ok()?,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid LASTINPUTINFO with cbSize set.
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return None;
    }
    // Both are milliseconds since boot that wrap every 49.7 days; the
    // wrapping difference is the time since the last input.
    // SAFETY: GetTickCount has no preconditions.
    let now = unsafe { GetTickCount() };
    Some(u64::from(now.wrapping_sub(info.dwTime)) / 1000)
}

fn read() -> OsAttentionState {
    OsAttentionState {
        locked: session_id().and_then(locked),
        idle_secs: idle_secs(),
    }
}

/// The Windows session the process runs in.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsAttention;

#[async_trait::async_trait]
impl OsAttention for WindowsAttention {
    fn os_session_id(&self) -> Option<String> {
        session_id().map(|id| id.to_string())
    }

    async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
        Ok(read())
    }

    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
        Ok(poll_changes(|| Some(read()), Duration::from_secs(1)))
    }
}
