// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeping OS-keystore calls from waiting on a prompt that nobody answers.
//!
//! Normative text: `specs/Encrypted-Chat-History-Database.md` § "Keystore
//! prompts and updates".
//!
//! On macOS the login Keychain asks the user before it releases an item to an
//! application that is not on the item's access list. For an ad-hoc-signed
//! build (every Nix build) that happens after every update, because such a
//! build's designated requirement is its cdhash. The call that triggered the
//! dialog waits until somebody answers it, which for a script, a background
//! job or an agent is never.
//!
//! This module gives callers two tools:
//!
//! - [`KeystoreInteraction`] says whether a user may be asked at all. When not,
//!   [`PendingKeystoreCall::start`] turns the Keychain's user interface off for
//!   the duration of the call (`SecKeychainSetUserInteractionAllowed`,
//!   <https://developer.apple.com/documentation/security/1393306-seckeychainsetuserinteractionallo>),
//!   so a read that would prompt fails at once instead; [`keystore_refusal`]
//!   recognises the answer.
//! - [`PendingKeystoreCall`] runs the call on a worker thread and lets callers
//!   wait for it with a bound. A call that outlives the bound keeps running
//!   (a blocked Security-framework call cannot be cancelled), and its result
//!   stays available to a later wait on the same handle.
//!
//! What "fails at once" answers, and why no dialog can appear: with the switch
//! off, the legacy file keychain sends a read with *null* item credentials
//! instead of the "prompt" credentials (`Globals::itemCredentials` in
//! <https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/Globals.cpp>,
//! used by `ItemImpl::getContent`, which `SecKeychainFindGenericPassword`
//! reaches). `securityd` asks `SecurityAgent` only while validating the
//! keychain-prompt ACL subject against a prompt sample
//! (`KeychainPromptAclSubject::validate` in
//! <https://github.com/apple-oss-distributions/securityd/blob/main/src/acl_keychain.cpp>);
//! with null credentials there is no such sample, so the access list simply
//! does not match and the read fails with `errSecAuthFailed` (-25293). That is
//! the answer an unapproved build gets, and it does not mean that anybody
//! clicked "Deny". `errSecInteractionNotAllowed` (-25308) is what a session
//! without a window server (SSH) or a locked keychain answers. So
//! [`KeystoreRefusal::is_explicit_denial`] treats an authorization failure as
//! a denial only when the caller let the Keychain ask.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a caller that may prompt waits for the user to answer a keystore
/// dialog before it reports the key as unavailable.
pub const KEYSTORE_PROMPT_WAIT: Duration = Duration::from_secs(120);

/// How long a caller that may not prompt waits for the keystore. With the
/// Keychain's user interface off the answer is immediate; the bound covers a
/// store that waits anyway (a Secret Service collection waiting to be
/// unlocked, an unresponsive keystore daemon).
pub const KEYSTORE_NON_INTERACTIVE_WAIT: Duration = Duration::from_secs(10);

/// Whether an OS keystore call may show the user a dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeystoreInteraction {
    /// A user may be asked; wait at most [`KEYSTORE_PROMPT_WAIT`] for the
    /// answer.
    Allowed,
    /// Nobody can answer: the keystore must refuse instead of asking. Waits at
    /// most [`KEYSTORE_NON_INTERACTIVE_WAIT`].
    NotAllowed,
}

impl KeystoreInteraction {
    /// The rule for a command-line process: a user can answer only when both
    /// standard input and standard error are terminals, that is, when somebody
    /// typed the command and sees its output. A command run by a script, a
    /// pipeline, a scheduler, a GUI or an agent's tool call has at least one
    /// of them redirected.
    pub const fn from_terminals(stdin_is_terminal: bool, stderr_is_terminal: bool) -> Self {
        if stdin_is_terminal && stderr_is_terminal {
            Self::Allowed
        } else {
            Self::NotAllowed
        }
    }

    /// [`Self::from_terminals`] for the running process.
    pub fn of_command_line_process() -> Self {
        use std::io::IsTerminal as _;
        Self::from_terminals(
            std::io::stdin().is_terminal(),
            std::io::stderr().is_terminal(),
        )
    }

    /// The longest a caller waits for a keystore call in this mode.
    pub const fn wait_bound(self) -> Duration {
        match self {
            Self::Allowed => KEYSTORE_PROMPT_WAIT,
            Self::NotAllowed => KEYSTORE_NON_INTERACTIVE_WAIT,
        }
    }
}

/// Why the keystore refused to release an item although it exists.
///
/// The status alone does not say whether a person refused: see
/// [`Self::is_explicit_denial`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeystoreRefusal {
    /// The keystore could not ask (`errSecInteractionNotAllowed`, -25308): its
    /// user interface was off, the session has no window server, or the
    /// keychain is locked.
    InteractionNotAllowed,
    /// The access list did not admit this program (`errSecAuthFailed`,
    /// -25293). After a dialog that is the user's "Deny"; with the user
    /// interface off it is the answer for any build nobody has approved yet,
    /// with no dialog at all (module docs).
    AuthFailed,
    /// A dialog was cancelled (`errSecUserCanceled`, -128).
    UserCanceled,
}

impl KeystoreRefusal {
    /// Whether this refusal is evidence that a person refused access: only a
    /// failure after a dialog the caller let the keystore show. Every other
    /// refusal means "not granted", which may equally be "nobody was asked".
    pub const fn is_explicit_denial(self, interaction: KeystoreInteraction) -> bool {
        match self {
            Self::InteractionNotAllowed => false,
            Self::AuthFailed | Self::UserCanceled => {
                matches!(interaction, KeystoreInteraction::Allowed)
            }
        }
    }
}

/// `errSecInteractionNotAllowed`
/// (<https://developer.apple.com/documentation/security/errsecinteractionnotallowed>).
pub const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
/// `errSecAuthFailed`, the legacy keychain's answer when the user clicks
/// "Deny", and also when the user interface is off and the item's access list
/// does not include the caller
/// (<https://developer.apple.com/documentation/security/errsecauthfailed>).
pub const ERR_SEC_AUTH_FAILED: i32 = -25293;
/// `errSecUserCanceled` (<https://developer.apple.com/documentation/security/errsecusercanceled>).
pub const ERR_SEC_USER_CANCELED: i32 = -128;

/// A platform status code carried as an error.
///
/// Credential-store implementations other than the native macOS one (test
/// doubles in particular, which run on every host) report a Keychain status
/// with it so [`keystore_refusal`] can classify it; the native store reports
/// `security_framework::base::Error`, which is recognised directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsStatusError(pub i32);

impl std::fmt::Display for OsStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "keystore status {}", self.0)
    }
}

impl std::error::Error for OsStatusError {}

/// Classify a `keyring_core` error as a refusal to release an existing item,
/// or `None` for every other failure.
pub fn keystore_refusal(err: &keyring_core::Error) -> Option<KeystoreRefusal> {
    let inner = match err {
        keyring_core::Error::PlatformFailure(inner)
        | keyring_core::Error::NoStorageAccess(inner) => inner.as_ref(),
        _ => return None,
    };
    match os_status(inner)? {
        ERR_SEC_INTERACTION_NOT_ALLOWED => Some(KeystoreRefusal::InteractionNotAllowed),
        ERR_SEC_AUTH_FAILED => Some(KeystoreRefusal::AuthFailed),
        ERR_SEC_USER_CANCELED => Some(KeystoreRefusal::UserCanceled),
        _ => None,
    }
}

/// The platform status code inside a store error, when it carries one.
fn os_status(inner: &(dyn std::error::Error + Send + Sync + 'static)) -> Option<i32> {
    if let Some(status) = inner.downcast_ref::<OsStatusError>() {
        return Some(status.0);
    }
    #[cfg(target_os = "macos")]
    if let Some(err) = inner.downcast_ref::<security_framework::base::Error>() {
        return Some(err.code());
    }
    None
}

/// Keeps the keystore's user interface off for the whole process while it is
/// alive. Only the macOS Keychain has such a switch; elsewhere this does
/// nothing.
///
/// The macOS switch is process-wide, so the guards are counted: the first one
/// turns the interface off (unless something else already had), and the last
/// one dropped turns it back on.
#[derive(Debug)]
#[must_use = "the keystore user interface is off only while the guard is alive"]
pub struct KeystoreUiSuppressed {
    _private: (),
}

impl KeystoreUiSuppressed {
    /// Turn the keystore user interface off until the guard is dropped.
    pub fn acquire() -> Self {
        #[cfg(target_os = "macos")]
        macos_ui::acquire();
        Self { _private: () }
    }
}

impl Drop for KeystoreUiSuppressed {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        macos_ui::release();
    }
}

/// Whether the Keychain may currently show its user interface in this process
/// (always `true` off macOS, which has no such switch).
pub fn keystore_ui_allowed() -> bool {
    #[cfg(target_os = "macos")]
    {
        security_framework::os::macos::keychain::SecKeychain::user_interaction_allowed()
            .unwrap_or(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

#[cfg(target_os = "macos")]
mod macos_ui {
    use security_framework::os::macos::keychain::{KeychainUserInteractionLock, SecKeychain};
    use std::sync::Mutex;

    /// Live guards, and the Security-framework lock that re-enables the user
    /// interface when dropped (`None` when the interface was already off when
    /// the first guard was taken: then it is not ours to turn back on).
    static STATE: Mutex<(usize, Option<KeychainUserInteractionLock>)> = Mutex::new((0, None));

    pub(super) fn acquire() {
        let mut state = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.0 == 0 && SecKeychain::user_interaction_allowed().unwrap_or(true) {
            // When the switch cannot be flipped the call may still prompt; the
            // caller's bounded wait (`PendingKeystoreCall::wait`) still holds.
            state.1 = SecKeychain::disable_user_interaction().ok();
        }
        state.0 += 1;
    }

    pub(super) fn release() {
        let mut state = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.0 = state.0.saturating_sub(1);
        if state.0 == 0 {
            // Dropping the lock re-enables the user interface.
            state.1 = None;
        }
    }
}

/// The state shared between a keystore call's worker thread and its waiters.
#[derive(Debug)]
enum CallState<T> {
    Running,
    Finished(T),
    /// The worker panicked; nothing will ever be delivered.
    Panicked,
}

struct CallShared<T> {
    state: Mutex<CallState<T>>,
    done: Condvar,
}

impl<T> CallShared<T> {
    fn lock(&self) -> MutexGuard<'_, CallState<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a bounded wait on a keystore call saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeystoreWait<T> {
    /// The call finished.
    Finished(T),
    /// The bound elapsed first; the call is still running.
    TimedOut,
    /// The call's worker panicked.
    Panicked,
}

/// A keystore call running on its own worker thread.
///
/// Clones share the call: every clone can wait for it, and each sees the same
/// result. The worker is detached, so a call that never returns (a dialog that
/// is never answered) costs one parked thread, not a hung caller.
///
/// The worker is deliberately a plain `std::thread`, never a tokio blocking
/// task: dropping a tokio runtime waits for every blocking task it started
/// (<https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html#shutdown>),
/// so a stuck Keychain call on the runtime's pool would hold the process at
/// exit long after the caller's bounded wait gave up. Nothing joins this
/// thread, and process exit does not wait for it.
pub struct PendingKeystoreCall<T> {
    shared: Arc<CallShared<T>>,
}

impl<T> Clone for PendingKeystoreCall<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T> std::fmt::Debug for PendingKeystoreCall<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never prints the result: it may be key material.
        let state = match &*self.shared.lock() {
            CallState::Running => "running",
            CallState::Finished(_) => "finished",
            CallState::Panicked => "panicked",
        };
        f.debug_struct("PendingKeystoreCall").field("state", &state).finish()
    }
}

impl<T: Clone + Send + 'static> PendingKeystoreCall<T> {
    /// Start `call` on a worker thread. With
    /// [`KeystoreInteraction::NotAllowed`] the keystore user interface is off
    /// for as long as the call runs ([`KeystoreUiSuppressed`]).
    ///
    /// # Errors
    ///
    /// The operating system's error when no thread can be started.
    pub fn start<F>(interaction: KeystoreInteraction, call: F) -> std::io::Result<Self>
    where
        F: FnOnce() -> T + Send + 'static,
    {
        let shared = Arc::new(CallShared {
            state: Mutex::new(CallState::Running),
            done: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        std::thread::Builder::new().name("ah-keystore-call".into()).spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _no_ui = (interaction == KeystoreInteraction::NotAllowed)
                    .then(KeystoreUiSuppressed::acquire);
                call()
            }));
            let mut state = worker_shared.lock();
            *state = match outcome {
                Ok(value) => CallState::Finished(value),
                Err(_) => CallState::Panicked,
            };
            drop(state);
            worker_shared.done.notify_all();
        })?;
        Ok(Self { shared })
    }

    /// Wait at most `bound` for the call to finish.
    pub fn wait(&self, bound: Duration) -> KeystoreWait<T> {
        let deadline = Instant::now() + bound;
        let mut state = self.shared.lock();
        loop {
            match &*state {
                CallState::Finished(value) => return KeystoreWait::Finished(value.clone()),
                CallState::Panicked => return KeystoreWait::Panicked,
                CallState::Running => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return KeystoreWait::TimedOut;
            }
            state = self
                .shared
                .done
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The result, when the call has finished; never waits.
    pub fn result_if_finished(&self) -> Option<T> {
        match &*self.shared.lock() {
            CallState::Finished(value) => Some(value.clone()),
            _ => None,
        }
    }

    /// Whether the call is still running.
    pub fn is_running(&self) -> bool {
        matches!(&*self.shared.lock(), CallState::Running)
    }

    /// Whether `self` and `other` are the same call.
    pub fn same_call(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

#[cfg(test)]
mod tests {
    //! No test double is needed for the waiting logic: the "keystore call" is
    //! an ordinary closure, and a call that blocks forever is a closure
    //! waiting on a channel nobody sends to.
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn interaction_is_allowed_only_with_both_terminals() {
        assert_eq!(
            KeystoreInteraction::from_terminals(true, true),
            KeystoreInteraction::Allowed
        );
        for (stdin, stderr) in [(false, true), (true, false), (false, false)] {
            assert_eq!(
                KeystoreInteraction::from_terminals(stdin, stderr),
                KeystoreInteraction::NotAllowed,
                "stdin terminal: {stdin}, stderr terminal: {stderr}"
            );
        }
        assert!(
            KeystoreInteraction::NotAllowed.wait_bound()
                < KeystoreInteraction::Allowed.wait_bound()
        );
    }

    #[test]
    fn a_call_that_never_returns_times_out_within_the_bound() {
        let (_never_sent, blocked) = mpsc::channel::<()>();
        // `Allowed`, so no test but the macOS one touches the process-wide
        // Keychain switch.
        let call = PendingKeystoreCall::start(KeystoreInteraction::Allowed, move || {
            // Blocks until the sender is dropped, which the test never does
            // before the wait ends.
            let _ = blocked.recv();
            1u8
        })
        .expect("start");
        let started = Instant::now();
        assert_eq!(
            call.wait(Duration::from_millis(200)),
            KeystoreWait::TimedOut
        );
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(200), "waited {waited:?}");
        assert!(waited < Duration::from_secs(5), "waited {waited:?}");
        assert!(call.is_running());
        assert_eq!(call.result_if_finished(), None);
    }

    #[test]
    fn a_late_result_is_kept_for_the_next_wait() {
        let (release, gate) = mpsc::channel::<()>();
        let call = PendingKeystoreCall::start(KeystoreInteraction::Allowed, move || {
            gate.recv().expect("released");
            42u32
        })
        .expect("start");
        assert_eq!(call.wait(Duration::from_millis(50)), KeystoreWait::TimedOut);
        let other_waiter = call.clone();
        assert!(other_waiter.same_call(&call));
        release.send(()).expect("release");
        assert_eq!(
            other_waiter.wait(Duration::from_secs(10)),
            KeystoreWait::Finished(42)
        );
        assert_eq!(call.result_if_finished(), Some(42));
        assert!(!call.is_running());
    }

    #[test]
    fn a_panicking_call_is_reported_not_awaited() {
        let call = PendingKeystoreCall::start(KeystoreInteraction::Allowed, || -> u8 {
            panic!("keystore call failed")
        })
        .expect("start");
        assert_eq!(call.wait(Duration::from_secs(10)), KeystoreWait::Panicked);
    }

    #[test]
    fn refusals_are_classified_by_status() {
        let wrap = |code| keyring_core::Error::PlatformFailure(Box::new(OsStatusError(code)));
        assert_eq!(
            keystore_refusal(&wrap(ERR_SEC_INTERACTION_NOT_ALLOWED)),
            Some(KeystoreRefusal::InteractionNotAllowed)
        );
        assert_eq!(
            keystore_refusal(&wrap(ERR_SEC_AUTH_FAILED)),
            Some(KeystoreRefusal::AuthFailed)
        );
        assert_eq!(
            keystore_refusal(&keyring_core::Error::NoStorageAccess(Box::new(
                OsStatusError(ERR_SEC_USER_CANCELED)
            ))),
            Some(KeystoreRefusal::UserCanceled)
        );
        // Not a refusal: the item does not exist, or another failure.
        assert_eq!(keystore_refusal(&keyring_core::Error::NoEntry), None);
        assert_eq!(keystore_refusal(&wrap(-25300)), None);
        assert_eq!(
            keystore_refusal(&keyring_core::Error::PlatformFailure("locked".into())),
            None
        );
    }

    /// An authorization failure is a person's refusal only when the caller let
    /// the keystore show a dialog; with the user interface off it is what an
    /// unapproved build gets without anybody being asked.
    #[test]
    fn only_a_refusal_after_an_allowed_dialog_is_a_denial() {
        use KeystoreInteraction::{Allowed, NotAllowed};
        assert!(KeystoreRefusal::AuthFailed.is_explicit_denial(Allowed));
        assert!(KeystoreRefusal::UserCanceled.is_explicit_denial(Allowed));
        assert!(!KeystoreRefusal::AuthFailed.is_explicit_denial(NotAllowed));
        assert!(!KeystoreRefusal::UserCanceled.is_explicit_denial(NotAllowed));
        assert!(!KeystoreRefusal::InteractionNotAllowed.is_explicit_denial(Allowed));
        assert!(!KeystoreRefusal::InteractionNotAllowed.is_explicit_denial(NotAllowed));
    }

    /// macOS only: the native store's own error type is classified, and the
    /// counted guard turns the Keychain user interface off for as long as any
    /// guard lives, then back on.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_native_errors_and_the_ui_switch() {
        let native = |code| {
            keyring_core::Error::PlatformFailure(Box::new(
                security_framework::base::Error::from_code(code),
            ))
        };
        assert_eq!(
            keystore_refusal(&native(ERR_SEC_INTERACTION_NOT_ALLOWED)),
            Some(KeystoreRefusal::InteractionNotAllowed)
        );
        assert_eq!(
            keystore_refusal(&native(ERR_SEC_AUTH_FAILED)),
            Some(KeystoreRefusal::AuthFailed)
        );

        assert!(keystore_ui_allowed(), "the interface starts on");
        let first = KeystoreUiSuppressed::acquire();
        let second = KeystoreUiSuppressed::acquire();
        assert!(!keystore_ui_allowed());
        drop(first);
        assert!(!keystore_ui_allowed(), "still off while a guard lives");
        drop(second);
        assert!(keystore_ui_allowed(), "back on after the last guard");
    }
}
