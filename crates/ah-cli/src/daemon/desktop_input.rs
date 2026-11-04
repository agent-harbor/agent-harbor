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

    use ah_core::desktop_input::{
        DesktopClass, DesktopOp, DesktopOutput, Grant, GrantSnapshot, GrantState,
    };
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

        async fn act(&self, op: &DesktopOp) -> Result<DesktopOutput, DesktopBackendError> {
            // Checked here, not left to the OS: without the grant the
            // accessibility API answers with an empty tree and drops events,
            // and the capture APIs answer with an empty frame. A capture needs
            // Screen Recording; everything else needs Accessibility.
            match op.class() {
                DesktopClass::Capture => {
                    if self.grants().screen_recording == GrantState::Denied {
                        return Err(DesktopBackendError::MissingGrant(Grant::ScreenRecording));
                    }
                }
                DesktopClass::Observe | DesktopClass::Input | DesktopClass::KillSwitch => {
                    if !macos_substrate::is_trusted(false) {
                        return Err(DesktopBackendError::MissingGrant(Grant::Accessibility));
                    }
                }
            }
            let performed = match op {
                DesktopOp::Click { x, y, button, .. } => provider::click_at(*x, *y, button)
                    .await
                    .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Type { text, .. } => provider::type_text(text)
                    .await
                    .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Key { combo, .. } => provider::press_key(combo)
                    .await
                    .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Scroll { x, y, delta_y, .. } => provider::scroll_at(*x, *y, *delta_y)
                    .await
                    .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Drag { from, to, .. } => provider::drag(*from, *to)
                    .await
                    .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Action {
                    target,
                    app,
                    path,
                    action,
                    value,
                } => provider::perform_action(
                    target.session.as_deref(),
                    target.force_new,
                    &target.endpoint,
                    app.as_deref(),
                    path,
                    action,
                    value.as_deref(),
                )
                .await
                .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Focus { target, app, path } => provider::focus_element(
                    target.session.as_deref(),
                    target.force_new,
                    &target.endpoint,
                    app.as_deref(),
                    path,
                )
                .await
                .map(|()| DesktopOutput::message(fake_message(op))),
                DesktopOp::Tree {
                    target,
                    app,
                    max_depth,
                    ..
                } => provider::fetch_tree(
                    target.session.as_deref(),
                    target.force_new,
                    &target.endpoint,
                    app.as_deref(),
                    *max_depth,
                )
                .await
                .and_then(|tree| with_data(op, &tree)),
                DesktopOp::Windows {
                    app,
                    focused,
                    workspace,
                } => provider::list_windows(app.as_deref(), *focused, workspace.as_deref())
                    .await
                    .and_then(|windows| with_data(op, &windows)),
                DesktopOp::ListApps => {
                    provider::list_apps().await.and_then(|apps| with_data(op, &apps))
                }
                DesktopOp::Screenshot { region, output } => {
                    crate::use_cmd::desktop::capture::macos_capture_still(
                        output.as_deref(),
                        region.as_deref(),
                    )
                    .await
                    .and_then(|manifest| with_data(op, &manifest))
                }
                DesktopOp::Record {
                    duration_secs,
                    output,
                } => crate::use_cmd::desktop::capture::macos_record_manifest(
                    output.as_deref(),
                    *duration_secs,
                )
                .await
                .and_then(|manifest| with_data(op, &manifest)),
                // No macOS OCR exists yet, so this is not a failure of the
                // operation but a capability this daemon does not have.
                DesktopOp::Ocr { .. } => {
                    return Err(DesktopBackendError::Unavailable(
                        "desktop OCR is not implemented on macOS".to_string(),
                    ));
                }
                // The service answers the kill switch itself and never sends
                // these here.
                DesktopOp::StopAll | DesktopOp::Resume => {
                    return Err(DesktopBackendError::Failed(
                        "the kill switch is not a backend operation".to_string(),
                    ));
                }
            };
            performed.map_err(|error| DesktopBackendError::Failed(format!("{error:#}")))
        }
    }

    /// The answer for a read: the verb's line and the value it read, as JSON.
    fn with_data<T: serde::Serialize>(op: &DesktopOp, value: &T) -> anyhow::Result<DesktopOutput> {
        Ok(DesktopOutput::with_data(
            fake_message(op),
            serde_json::to_value(value)?,
        ))
    }
}
