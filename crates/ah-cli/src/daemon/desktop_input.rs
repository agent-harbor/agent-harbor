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
//!   that holds the Accessibility grant: the daemon launchd started
//!   (DMI-AREQ1 decision D6; a daemon it did not start hands over first).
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
///
/// On macOS the service carries the launchd check of DMI-AREQ1 decision D6
/// (`ah_server::launchd_start::LaunchdIdentity`): a daemon launchd did not
/// start hands over to one it did before it serves a desktop request. Under
/// the test harness there is no launchd route, so no check.
pub(crate) fn service_for_this_daemon(pid_file: &std::path::Path) -> Option<Arc<DesktopService>> {
    #[cfg(target_os = "macos")]
    {
        let launch: Option<Arc<dyn ah_server::desktop_input::LaunchIdentity>> =
            match super::launchd_start::launchd_route_for_this_process() {
                Ok(Some(route)) => Some(Arc::new(ah_server::launchd_start::LaunchdIdentity::new(
                    route,
                    pid_file.to_path_buf(),
                ))),
                Ok(None) => None,
                Err(error) => {
                    // Without a route the hand-over cannot be asked for; a
                    // request is then refused as a failed hand-over, never
                    // served by a daemon of the wrong identity.
                    tracing::warn!(error = %format!("{error:#}"), "no launchd route for the desktop hand-over");
                    Some(Arc::new(NoLaunchdRoute(format!("{error:#}"))))
                }
            };
        Some(Arc::new(
            DesktopService::new(
                Arc::new(native::NativeMacBackend::default()),
                DesktopServiceOptions::production(),
            )
            .with_launch_identity(launch),
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid_file;
        None
    }
}

/// The launch check of a daemon whose launchd route could not be resolved.
#[cfg(target_os = "macos")]
struct NoLaunchdRoute(String);

#[cfg(target_os = "macos")]
impl ah_server::desktop_input::LaunchIdentity for NoLaunchdRoute {
    fn ready(&self) -> Result<(), ah_server::desktop_input::DesktopRefusal> {
        Err(ah_server::desktop_input::DesktopRefusal {
            code: ah_core::desktop_input::CODE_HANDOVER_FAILED,
            grant: None,
            message: format!(
                "the Agent Harbor daemon cannot ask launchd for a successor ({}); nothing was performed",
                self.0
            ),
        })
    }
}

#[cfg(target_os = "macos")]
mod native {
    //! The macOS backend. It delegates to the same provider functions the
    //! `ah` process used to call directly, so the input path is unchanged;
    //! only the process that calls them differs.

    use std::collections::HashSet;
    use std::sync::Mutex;

    use ah_core::desktop_input::{
        DesktopClass, DesktopOp, DesktopOutput, Grant, GrantSnapshot, GrantState, RequestOutcome,
    };
    use ah_server::desktop_input::{DesktopBackend, DesktopBackendError, fake_message};
    use async_trait::async_trait;

    use crate::use_cmd::desktop::{macos_substrate, provider};

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        /// `CGPreflightScreenCaptureAccess`: whether this process may capture
        /// the screen, without showing a prompt.
        fn CGPreflightScreenCaptureAccess() -> bool;
        /// `CGRequestScreenCaptureAccess`: show the Screen Recording prompt for
        /// this process (the OS may decline to show it again).
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    /// Whether the daemon's process holds Screen Recording. Unlike the
    /// Accessibility check, the OS offers no "denied" answer here, only "not
    /// given", so [`NativeMacBackend::grants`] tells "not asked yet" apart by
    /// its own record of the requests it made.
    fn screen_recording_granted() -> bool {
        // SAFETY: an argument-less query of the CoreGraphics framework linked
        // above; it has no preconditions and does not block.
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    /// Performs input through the native macOS accessibility and event APIs,
    /// inside the daemon process. It remembers which grants it has asked the
    /// OS for, because a second request for a grant still missing is not shown
    /// by the OS again (GA8, `RequestOutcome::OsSuppressed`).
    #[derive(Default)]
    pub struct NativeMacBackend {
        requested: Mutex<HashSet<Grant>>,
    }

    impl NativeMacBackend {
        fn asked_before(&self, grant: Grant) -> bool {
            self.requested
                .lock()
                .map(|requested| requested.contains(&grant))
                .unwrap_or(false)
        }
    }

    #[async_trait]
    impl DesktopBackend for NativeMacBackend {
        fn grants(&self) -> GrantSnapshot {
            let accessibility = if macos_substrate::is_trusted(false) {
                GrantState::Granted
            } else {
                GrantState::Denied
            };
            // Screen Recording: given, or refused after this daemon asked for
            // it, or not yet asked (the OS does not tell the two apart).
            let screen_recording = if screen_recording_granted() {
                GrantState::Granted
            } else if self.asked_before(Grant::ScreenRecording) {
                GrantState::Denied
            } else {
                GrantState::NotDetermined
            };
            GrantSnapshot {
                accessibility,
                screen_recording,
                holder: "Agent Harbor".to_string(),
                automating: false,
                app_bundle_required: None,
            }
        }

        fn request_grant(&self, grant: Grant) -> RequestOutcome {
            let given = match grant {
                Grant::Accessibility => macos_substrate::is_trusted(false),
                Grant::ScreenRecording => screen_recording_granted(),
            };
            if given {
                return RequestOutcome::AlreadyGranted;
            }
            let first = match self.requested.lock() {
                Ok(mut requested) => requested.insert(grant),
                Err(_) => return RequestOutcome::Failed,
            };
            match grant {
                // Passing `true` shows the system dialog; the return value is
                // the state before the dialog and is not needed here.
                Grant::Accessibility => {
                    let _ = macos_substrate::is_trusted(true);
                }
                Grant::ScreenRecording => {
                    // SAFETY: as for the preflight above. The request shows the
                    // system prompt for this process and returns at once.
                    let _ = unsafe { CGRequestScreenCaptureAccess() };
                }
            }
            if first {
                RequestOutcome::PromptRaised
            } else {
                RequestOutcome::OsSuppressed
            }
        }

        async fn act(&self, op: &DesktopOp) -> Result<DesktopOutput, DesktopBackendError> {
            // Checked here, not left to the OS: without the grant the
            // accessibility API answers with an empty tree and drops events,
            // and the capture APIs answer with an empty frame. A capture needs
            // Screen Recording; everything else needs Accessibility.
            match op.class() {
                DesktopClass::Capture => {
                    if !screen_recording_granted() {
                        return Err(DesktopBackendError::MissingGrant(Grant::ScreenRecording));
                    }
                }
                DesktopClass::Observe | DesktopClass::Input | DesktopClass::KillSwitch => {
                    if !macos_substrate::is_trusted(false) {
                        return Err(DesktopBackendError::MissingGrant(Grant::Accessibility));
                    }
                }
            }
            // A caller the daemon admits uses the operator's login-session
            // desktop if one runs; starting one (an Appium server on the
            // operator's own session, outliving the request) is the operator's
            // decision, so the caller's `force_new` is not honoured (SEC-498).
            const NEVER_START_A_LOGIN_SESSION: bool = false;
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
                    NEVER_START_A_LOGIN_SESSION,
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
                    NEVER_START_A_LOGIN_SESSION,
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
                    NEVER_START_A_LOGIN_SESSION,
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
                // Raising a window by its id needs the window-to-element mapping
                // of the macOS substrate, which is NEEDS-LIVE (M11). Until it
                // exists the daemon says so, and the link is still delivered.
                DesktopOp::FocusWindow { window_id, .. } => {
                    return Err(DesktopBackendError::Unavailable(format!(
                        "raising window {window_id} is not implemented on macOS yet"
                    )));
                }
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
