// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS back-end (`specs/UI-Introspection-and-Steering-Broker.md`
//! § Client Attention Reports, the ah-background bullet):
//!
//! - The lock is `CGSSessionScreenIsLocked` in the login session's
//!   dictionary from `CGSessionCopyCurrentDictionary`
//!   (<https://developer.apple.com/documentation/coregraphics/1454778-cgsessioncopycurrentdictionary>),
//!   present and true while the screen is locked and absent while it is
//!   not. A process outside any GUI session gets no dictionary, and then
//!   the lock and the session id are unknown.
//! - The idle time is `CGEventSourceSecondsSinceLastEventType` over the
//!   combined session state and any input event
//!   (<https://developer.apple.com/documentation/coregraphics/1408790-cgeventsourcesecondssincelasteve>).
//! - The session id is the dictionary's `kCGSSessionAuditIDKey`, the login
//!   session's audit session id. The public dictionary omits the
//!   WindowServer's `kCGSSessionIDKey`, which only the private session
//!   calls expose.
//!
//! macOS announces lock changes only as distributed notifications, which
//! need a run loop; the state is polled every second instead
//! ([`crate::poll_changes`]), which meets the spec's "within 1 s".

use crate::{OsAttention, OsAttentionError, OsAttentionState, poll_changes};
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use futures::stream::BoxStream;
use std::time::Duration;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
}

/// `kCGEventSourceStateCombinedSessionState`: input from every source in
/// the session.
const COMBINED_SESSION_STATE: i32 = 0;
/// `kCGAnyInputEventType`.
const ANY_INPUT_EVENT: u32 = u32::MAX;

/// The calling process's login session dictionary; `None` outside a GUI
/// session.
fn session_dictionary() -> Option<CFDictionary<CFString, CFType>> {
    // SAFETY: CGSessionCopyCurrentDictionary takes no arguments and returns
    // either NULL or a dictionary the caller owns (the Create rule).
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a non-NULL, owned CFDictionary with CFString keys.
    Some(unsafe { CFDictionary::wrap_under_create_rule(raw) })
}

/// The session's lock state and id from its dictionary.
fn lock_and_session() -> (Option<bool>, Option<String>) {
    let Some(dictionary) = session_dictionary() else {
        return (None, None);
    };
    let locked = dictionary
        .find(CFString::from_static_string("CGSSessionScreenIsLocked"))
        .map_or(Some(false), |value| {
            value.downcast::<CFBoolean>().map(bool::from)
        });
    let session = dictionary
        .find(CFString::from_static_string("kCGSSessionAuditIDKey"))
        .and_then(|value| value.downcast::<CFNumber>())
        .and_then(|number| number.to_i64())
        .map(|id| id.to_string());
    (locked, session)
}

fn idle_secs() -> Option<u64> {
    // SAFETY: plain value arguments; the call has no other preconditions.
    let secs =
        unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) };
    if secs.is_finite() && secs >= 0.0 {
        // Truncating to whole seconds is the intent.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(secs as u64)
    } else {
        None
    }
}

fn read() -> OsAttentionState {
    OsAttentionState {
        locked: lock_and_session().0,
        idle_secs: idle_secs(),
    }
}

/// The macOS login session the process runs in.
#[derive(Debug, Clone, Copy, Default)]
pub struct MacAttention;

#[async_trait::async_trait]
impl OsAttention for MacAttention {
    fn os_session_id(&self) -> Option<String> {
        lock_and_session().1
    }

    async fn state(&self) -> Result<OsAttentionState, OsAttentionError> {
        Ok(read())
    }

    async fn changes(&self) -> Result<BoxStream<'static, OsAttentionState>, OsAttentionError> {
        Ok(poll_changes(|| Some(read()), Duration::from_secs(1)))
    }
}
