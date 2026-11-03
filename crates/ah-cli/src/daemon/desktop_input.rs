// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's desktop input service, as this daemon builds it (GA7,
//! DMI-AREQ1).
//!
//! The authorization, consent, capability, rate limit and audit are
//! `ah_server::desktop_input`. This module chooses the backend that performs
//! the input in this daemon's process:
//!
//! * On macOS, [`NativeMacBackend`] calls the existing accessibility and
//!   `CGEvent` code of `use_cmd::desktop::provider`, now inside the daemon
//!   that holds the Accessibility grant. This is the one process the grant is
//!   given to (the spec's identity rules, launchd start and hand-over are GA7
//!   gaps; see the milestone report).
//! * Elsewhere there is no backend, and the daemon answers desktop requests
//!   `backend-unavailable`. Linux and Windows keep their own desktop paths.
//!
//! There is deliberately no environment switch to a fake backend here. A
//! daemon started from a shell with such a variable would report input as
//! performed while performing none, so the fake is only ever built by tests,
//! which host the service in their own process.

use std::sync::Arc;

use ah_server::desktop_input::DesktopService;
#[cfg(target_os = "macos")]
use ah_server::desktop_input::DesktopServiceOptions;

/// The desktop input service this daemon serves its control socket with, or
/// `None` when this daemon has no desktop backend.
pub(crate) fn service_for_this_daemon() -> Option<Arc<DesktopService>> {
    #[cfg(target_os = "macos")]
    {
        Some(Arc::new(DesktopService::new(
            Arc::new(native::NativeMacBackend),
            DesktopServiceOptions::production(),
        )))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
mod native {
    //! The macOS backend. It delegates to the same provider functions the
    //! `ah` process used to call directly, so the input path is unchanged;
    //! only the process that calls them differs.

    use ah_core::desktop_input::{DesktopOp, Grant, GrantSnapshot, GrantState};
    use ah_server::desktop_input::{DesktopBackend, DesktopBackendError, fake_message};
    use async_trait::async_trait;

    use crate::use_cmd::desktop::{macos_substrate, provider};

    /// Performs input through the native macOS accessibility and event APIs,
    /// inside the daemon process.
    pub struct NativeMacBackend;

    #[async_trait]
    impl DesktopBackend for NativeMacBackend {
        fn grants(&self) -> GrantSnapshot {
            let accessibility = if macos_substrate::is_trusted(false) {
                GrantState::Granted
            } else {
                GrantState::Denied
            };
            GrantSnapshot {
                accessibility,
                // The Screen Recording probe is GA8's; until then it is not
                // reported as granted or denied.
                screen_recording: GrantState::NotDetermined,
                holder: "Agent Harbor".to_string(),
                eligible: true,
                automating: false,
            }
        }

        async fn act(&self, op: &DesktopOp) -> Result<String, DesktopBackendError> {
            // Checked here, not left to the OS: without the grant the
            // accessibility API answers with an empty tree and drops events.
            if !macos_substrate::is_trusted(false) {
                return Err(DesktopBackendError::MissingGrant(Grant::Accessibility));
            }
            let performed = match op {
                DesktopOp::Click { x, y, button, .. } => provider::click_at(*x, *y, button).await,
                DesktopOp::Type { text, .. } => provider::type_text(text).await,
                DesktopOp::Key { combo, .. } => provider::press_key(combo).await,
                DesktopOp::Scroll { x, y, delta_y, .. } => {
                    provider::scroll_at(*x, *y, *delta_y).await
                }
                DesktopOp::Drag { from, to, .. } => provider::drag(*from, *to).await,
                // The service answers the kill switch itself and never sends
                // these here.
                DesktopOp::StopAll | DesktopOp::Resume => {
                    return Err(DesktopBackendError::Failed(
                        "the kill switch is not a backend operation".to_string(),
                    ));
                }
            };
            performed
                .map(|()| fake_message(op))
                .map_err(|error| DesktopBackendError::Failed(format!("{error:#}")))
        }
    }
}
