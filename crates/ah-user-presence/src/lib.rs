// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OS user-presence confirmation for step-up grants
//! (`specs/Sensitive-Data-Sources.md` § "Step-up", method `os-user-presence`).
//!
//! The daemon asks the operating system to confirm that the user is present:
//!
//! - **macOS**: `LAContext evaluatePolicy:localizedReason:reply:` with
//!   `LAPolicyDeviceOwnerAuthentication`, which accepts Touch ID, an Apple
//!   Watch or the login password
//!   (<https://developer.apple.com/documentation/localauthentication/lacontext/evaluatepolicy(_:localizedreason:reply:)>).
//! - **Windows**: Windows Hello through
//!   `Windows.Security.Credentials.UI.UserConsentVerifier.RequestVerificationAsync`
//!   (<https://learn.microsoft.com/en-us/uwp/api/windows.security.credentials.ui.userconsentverifier>).
//! - **Other platforms** have no such service; [`SystemUserPresence`] reports
//!   itself unavailable there, and the daemon offers the history passphrase
//!   or a passkey instead.
//!
//! The person credential of an approval request (APR-AREQ6 of
//! `specs/Interactive-Login-Requests.md`) takes its confirmation from
//! [`person_presence`]: the services above on macOS and Windows, and on Linux
//! polkit asking for the user's own password ([`polkit::PolkitPresence`]),
//! which the data-access step-up does not use.
//!
//! The prompt is drawn by the OS, so another process of the same user cannot
//! answer it. That is the property the step-up relies on: malware can *ask*
//! for a step-up, but only the user can grant one, and the prompt makes the
//! attempt visible.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// How long the daemon waits for the user to answer an OS prompt before it
/// treats the step-up as declined.
pub const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// Whether this host can confirm user presence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Available,
    /// Not available, and why (no biometrics or password policy enrolled, an
    /// unsupported platform, a framework error).
    Unavailable(String),
}

impl Availability {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

/// The user's answer to a presence prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceOutcome {
    /// The user confirmed (biometric match, password, Windows Hello PIN).
    Confirmed,
    /// The user cancelled, failed or did not answer in time; the reason is
    /// the OS's description and carries no secret.
    Declined(String),
}

/// A presence prompt that could not be shown or did not complete.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PresenceError {
    #[error("user presence is not available on this host: {0}")]
    Unavailable(String),
    #[error("the user-presence prompt failed: {0}")]
    Failed(String),
}

/// Confirms that the user is present.
#[async_trait::async_trait]
pub trait UserPresence: Send + Sync + fmt::Debug {
    /// Whether [`Self::confirm`] can succeed on this host. Cheap enough to
    /// call per request.
    fn availability(&self) -> Availability;

    /// Show the OS prompt with `reason` and wait for the user's answer, at
    /// most [`PROMPT_TIMEOUT`].
    async fn confirm(&self, reason: &str) -> Result<PresenceOutcome, PresenceError>;
}

/// The host's own user-presence service (see the module documentation).
///
/// Prompts are serialized: a second request waits for the first prompt to be
/// answered, so a caller cannot stack OS dialogs on the user's screen.
#[derive(Debug, Default)]
pub struct SystemUserPresence {
    prompt: tokio::sync::Mutex<()>,
}

impl SystemUserPresence {
    pub fn new() -> Self {
        Self::default()
    }

    /// As a shareable trait object.
    pub fn shared() -> Arc<dyn UserPresence> {
        Arc::new(Self::new())
    }
}

#[async_trait::async_trait]
impl UserPresence for SystemUserPresence {
    fn availability(&self) -> Availability {
        platform::availability()
    }

    async fn confirm(&self, reason: &str) -> Result<PresenceOutcome, PresenceError> {
        if let Availability::Unavailable(why) = platform::availability() {
            return Err(PresenceError::Unavailable(why));
        }
        let _one_prompt_at_a_time = self.prompt.lock().await;
        let reason = reason.to_owned();
        // The platform calls block until the user answers; keep them off the
        // async workers.
        tokio::task::spawn_blocking(move || platform::confirm(&reason))
            .await
            .map_err(|error| PresenceError::Failed(format!("the prompt task failed: {error}")))?
    }
}

#[cfg(target_os = "linux")]
pub mod polkit;

/// The OS confirmation behind the person credential of an approval request
/// (APR-AREQ6): [`SystemUserPresence`] on macOS and Windows, polkit on Linux
/// ([`PolkitUserPresence`]), and an unavailable service elsewhere. This is the
/// only constructor a deployment uses; a test double is injected by the code
/// that builds the server, never chosen by configuration.
pub fn person_presence() -> Arc<dyn UserPresence> {
    #[cfg(target_os = "linux")]
    {
        Arc::new(PolkitUserPresence::default())
    }
    #[cfg(not(target_os = "linux"))]
    {
        SystemUserPresence::shared()
    }
}

/// polkit as a [`UserPresence`], one prompt at a time (see [`polkit`]).
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
pub struct PolkitUserPresence {
    polkit: polkit::PolkitPresence,
    prompt: tokio::sync::Mutex<()>,
}

#[cfg(target_os = "linux")]
#[async_trait::async_trait]
impl UserPresence for PolkitUserPresence {
    fn availability(&self) -> Availability {
        self.polkit.availability()
    }

    async fn confirm(&self, reason: &str) -> Result<PresenceOutcome, PresenceError> {
        let _one_prompt_at_a_time = self.prompt.lock().await;
        let polkit = self.polkit.clone();
        let reason = reason.to_owned();
        let task = tokio::task::spawn_blocking(move || polkit.confirm(&reason));
        match tokio::time::timeout(PROMPT_TIMEOUT, task).await {
            Ok(joined) => joined.map_err(|error| {
                PresenceError::Failed(format!("the prompt task failed: {error}"))
            })?,
            Err(_) => Ok(PresenceOutcome::Declined(
                "the prompt was not answered in time".to_string(),
            )),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    //! `LAContext` through the Objective-C runtime.

    use super::{Availability, PROMPT_TIMEOUT, PresenceError, PresenceOutcome};
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSError, NSString};

    #[link(name = "LocalAuthentication", kind = "framework")]
    unsafe extern "C" {}

    /// `LAPolicyDeviceOwnerAuthentication` (`LAPublicDefines.h`): biometrics,
    /// an Apple Watch, or the login password as the fallback.
    const LA_POLICY_DEVICE_OWNER_AUTHENTICATION: isize = 2;

    fn context() -> Result<Retained<AnyObject>, String> {
        let class = AnyClass::get(c"LAContext")
            .ok_or_else(|| "the LocalAuthentication framework is not loaded".to_string())?;
        // SAFETY: `+new` on an NSObject subclass returns a retained instance
        // or nil.
        let context: Option<Retained<AnyObject>> = unsafe { msg_send![class, new] };
        context.ok_or_else(|| "LAContext could not be created".to_string())
    }

    fn describe(error: *mut NSError) -> String {
        // SAFETY: the framework passes nil or a valid NSError.
        unsafe { error.as_ref() }
            .map(|error| format!("{} (code {})", error.localizedDescription(), error.code()))
            .unwrap_or_else(|| "no reason given".to_string())
    }

    pub(super) fn availability() -> Availability {
        let context = match context() {
            Ok(context) => context,
            Err(why) => return Availability::Unavailable(why),
        };
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: `canEvaluatePolicy:error:` takes an LAPolicy (NSInteger)
        // and an `NSError **` out-parameter, and returns BOOL.
        let can: Bool = unsafe {
            msg_send![
                &*context,
                canEvaluatePolicy: LA_POLICY_DEVICE_OWNER_AUTHENTICATION,
                error: &mut error
            ]
        };
        if can.as_bool() {
            Availability::Available
        } else {
            Availability::Unavailable(describe(error))
        }
    }

    pub(super) fn confirm(reason: &str) -> Result<PresenceOutcome, PresenceError> {
        let context = context().map_err(PresenceError::Unavailable)?;
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let reply = RcBlock::new(move |success: Bool, error: *mut NSError| {
            let answer = if success.as_bool() {
                Ok(())
            } else {
                Err(describe(error))
            };
            // The receiver may have timed out and gone; nothing to do then.
            let _ = sender.try_send(answer);
        });
        let reason = NSString::from_str(reason);
        // SAFETY: `evaluatePolicy:localizedReason:reply:` takes an LAPolicy,
        // an NSString and a `void (^)(BOOL, NSError *)` block, which the
        // framework copies; it returns immediately and calls the block once
        // on a private queue.
        let _: () = unsafe {
            msg_send![
                &*context,
                evaluatePolicy: LA_POLICY_DEVICE_OWNER_AUTHENTICATION,
                localizedReason: &*reason,
                reply: &*reply
            ]
        };
        match receiver.recv_timeout(PROMPT_TIMEOUT) {
            Ok(Ok(())) => Ok(PresenceOutcome::Confirmed),
            Ok(Err(why)) => Ok(PresenceOutcome::Declined(why)),
            Err(_) => {
                // SAFETY: `invalidate` cancels the pending evaluation.
                let _: () = unsafe { msg_send![&*context, invalidate] };
                Ok(PresenceOutcome::Declined(
                    "the prompt was not answered in time".to_string(),
                ))
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    //! Windows Hello through `UserConsentVerifier`.

    use super::{Availability, PresenceError, PresenceOutcome};
    use windows::Security::Credentials::UI::{
        UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
    };
    use windows::core::HSTRING;

    pub(super) fn availability() -> Availability {
        match UserConsentVerifier::CheckAvailabilityAsync().and_then(|operation| operation.get()) {
            Ok(UserConsentVerifierAvailability::Available) => Availability::Available,
            Ok(other) => Availability::Unavailable(format!(
                "Windows Hello is not set up or not available (availability {})",
                other.0
            )),
            Err(error) => Availability::Unavailable(format!("Windows Hello: {error}")),
        }
    }

    pub(super) fn confirm(reason: &str) -> Result<PresenceOutcome, PresenceError> {
        let result = UserConsentVerifier::RequestVerificationAsync(&HSTRING::from(reason))
            .and_then(|operation| operation.get())
            .map_err(|error| PresenceError::Failed(format!("Windows Hello: {error}")))?;
        Ok(match result {
            UserConsentVerificationResult::Verified => PresenceOutcome::Confirmed,
            UserConsentVerificationResult::Canceled => {
                PresenceOutcome::Declined("the user cancelled Windows Hello".to_string())
            }
            UserConsentVerificationResult::RetriesExhausted => {
                PresenceOutcome::Declined("too many failed Windows Hello attempts".to_string())
            }
            other => PresenceOutcome::Declined(format!(
                "Windows Hello did not verify the user (result {})",
                other.0
            )),
        })
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::{Availability, PresenceError, PresenceOutcome};

    const WHY: &str = "this platform has no OS user-presence service; use the history passphrase \
                       or a passkey";

    pub(super) fn availability() -> Availability {
        Availability::Unavailable(WHY.to_string())
    }

    pub(super) fn confirm(_reason: &str) -> Result<PresenceOutcome, PresenceError> {
        Err(PresenceError::Unavailable(WHY.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off macOS and Windows there is no presence service, and asking for one
    /// fails instead of succeeding. On those platforms the prompt needs a
    /// human, so it is not exercised here.
    #[cfg(not(any(target_os = "macos", windows)))]
    #[tokio::test]
    async fn without_an_os_service_presence_is_unavailable_and_never_confirmed() {
        let presence = SystemUserPresence::new();
        assert!(!presence.availability().is_available());
        let outcome = presence.confirm("test").await;
        assert!(
            matches!(outcome, Err(PresenceError::Unavailable(_))),
            "{outcome:?}"
        );
    }

    #[test]
    fn availability_reports_its_state() {
        assert!(Availability::Available.is_available());
        assert!(!Availability::Unavailable("x".into()).is_available());
    }
}
