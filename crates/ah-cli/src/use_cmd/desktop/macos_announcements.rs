// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS *notification* fallback for screen-reader speech capture (M3.b2).
//!
//! # What this is, and what it is not
//!
//! M3.b1's production path taps the place where speech is *synthesised*: an
//! `AVSpeechSynthesisProviderAudioUnit` app extension registered under
//! `com.apple.AudioUnit-Speech`, selected as VoiceOver's primary voice. Every
//! utterance VoiceOver produces — focus readout, labels, hints, earcons —
//! passes through it, because that is the only way the audio gets made.
//!
//! This module taps something categorically smaller and one layer higher:
//! `NSAccessibilityAnnouncementRequestedNotification`. Read the SDK comment
//! literally (`AppKit.framework/Headers/NSAccessibilityConstants.h`):
//!
//! > This notification allows an application to request that an announcement
//! > be made to the user by an assistive application such as VoiceOver.
//!
//! It is a *request an application posts*, not a tap on what a screen reader
//! says. The consequences are exact and worth stating up front, because they
//! bound what any test built on this path can assert:
//!
//! * **Observable:** announcements an application posts on purpose, via
//!   `NSAccessibilityPostNotificationWithUserInfo(NSApp,
//!   NSAccessibilityAnnouncementRequestedNotification, …)` — live-region
//!   updates, status changes, "changes were saved". The announcement text
//!   arrives verbatim under `kAXAnnouncementKey`, as plain text rather than as
//!   SSML.
//! * **Not observable:** everything VoiceOver generates *itself*. Tabbing to a
//!   control and hearing "Username edit text" produces no announcement
//!   notification — that sentence is composed by VoiceOver out of the element's
//!   role, title and value, and never exists as a posted string. Nor do hints,
//!   earcons, verbosity changes, the rotor, or "read all".
//!
//! So this is a genuine *fallback*, in the strict sense: it recovers a subset,
//! and the subset is "what the application chose to say", not "what the user
//! heard". M3.b2's test is scoped to exactly that subset — it triggers an
//! announcement in the fixture and requires the normalized utterance to come
//! back through the same public event schema.
//!
//! # Why a fallback exists at all
//!
//! `AVSpeechSynthesisProviderAudioUnit` is annotated
//! `API_AVAILABLE(ios(16.0), macos(13.0), tvos(16.0))`. Below macOS 13.0 there
//! is no synthesis-provider API to register, so the provider path cannot exist
//! there at any price. `NSAccessibilityAnnouncementRequestedNotification` is
//! `API_AVAILABLE(macos(10.7))`. That gap, 10.7 versus 13.0, is the whole of
//! the "older managed test images" the milestone names.
//!
//! `AXObserverCreateWithInfoCallback` — the only observer entry point that
//! delivers the notification's `userInfo`, and therefore the announcement
//! string — carries no availability macro in the pinned SDK header, so the
//! notification's annotation is what dates this path rather than the
//! observer's.
//!
//! See [`super::speech::resolve_macos_speech_backend`] for where that floor is
//! encoded, and the M3.b2 milestone entry for what is and is not measured.
//!
//! # Mechanism
//!
//! `AXObserverCreateWithInfoCallback` is the load-bearing choice. The older
//! `AXObserverCreate` hands the callback only the observer, the element and the
//! notification name — no `userInfo`, and therefore no announcement text, which
//! makes it useless here. The info variant delivers a `CFDictionary` carrying
//! `kAXAnnouncementKey` (the localized string) and `kAXPriorityKey`.
//!
//! The observer is registered on the *application* element, because
//! `NSAccessibilityPostNotificationWithUserInfo` is documented to be posted for
//! the application element ("This notification should be posted for the
//! application element"), and AX notification delivery is per-element.
//!
//! Registering requires the Accessibility grant like every other AX client, so
//! on the managed executor image this runs through the isolated-session
//! dispatch that attributes the work to the signed bundle identity.

use ah_domain_types::speech_events::SpeechEventKind;

#[cfg(target_os = "macos")]
use anyhow::{Context, Result, bail};

#[cfg(target_os = "macos")]
use core_foundation::base::TCFType;
#[cfg(target_os = "macos")]
use core_foundation::string::{CFString, CFStringRef};
#[cfg(target_os = "macos")]
use std::ffi::c_void;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// The pure half: normalization and classification
// ---------------------------------------------------------------------------

/// Collapse an announcement into the normalized text the public schema carries.
///
/// The rule is deliberately the *same* one the M3.b1 provider applies to the
/// tail of its SSML pipeline (`AHNormalizeSSML` in
/// `fixtures/computer-use/speech-provider/ah_speech_provider.m`): whitespace
/// **and C0 control characters** are token separators, runs collapse to a
/// single space, and the result is trimmed. One schema means one spelling of
/// the same utterance regardless of which macOS path captured it, so a
/// consumer cannot tell the paths apart by the text.
///
/// Control characters matter here for a different reason than they do on the
/// provider path. There they are VoiceOver's earcons spliced into SSML; here
/// they are whatever an application put in its announcement string — a stray
/// `\u{1}`, a newline in a multi-line status message. Either way they are not
/// text, and an event whose text normalizes to nothing is dropped by the
/// caller rather than published as a control character.
pub fn normalize_announcement(raw: &str) -> String {
    raw.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Classify an utterance into the shared [`SpeechEventKind`].
///
/// A transliteration of `_classify_kind` in
/// `fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py` and of
/// `AHClassifyKind` in
/// `fixtures/computer-use/speech-provider/ah_speech_provider.m` — the same word
/// lists, in the same precedence. All three have to agree, because the public
/// schema promises one `kind` for one utterance no matter which of the three
/// taps produced it, and
/// `tests/computer-use/e2e_macos_voiceover_notification_fallback_on_older_image.sh`
/// compares the three implementations rather than trusting this comment.
pub fn classify_kind(text: &str) -> SpeechEventKind {
    let lower = text.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));

    if has(&["alert", "notification", "error", "warning"]) {
        return SpeechEventKind::Alert;
    }
    if has(&["focused", "selected", "checked", "expanded"]) {
        return SpeechEventKind::State;
    }
    if has(&["button", "text field", "label", "link", "heading"]) {
        return SpeechEventKind::Label;
    }
    SpeechEventKind::Announcement
}

// ---------------------------------------------------------------------------
// Raw framework bindings
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
type AXUIElementRef = *mut c_void;
#[cfg(target_os = "macos")]
type AXObserverRef = *mut c_void;
#[cfg(target_os = "macos")]
type CFDictionaryRef = *const c_void;
#[cfg(target_os = "macos")]
type CFRunLoopSourceRef = *mut c_void;
#[cfg(target_os = "macos")]
type AXError = i32;

/// `kAXErrorAPIDisabled` — the process holds no Accessibility grant.
#[cfg(target_os = "macos")]
const AX_ERROR_API_DISABLED: AXError = -25211;
/// `kAXErrorNotificationUnsupported` — the target does not publish this
/// notification.
#[cfg(target_os = "macos")]
const AX_ERROR_NOTIFICATION_UNSUPPORTED: AXError = -25204;

/// `kAXAnnouncementRequestedNotification`, from
/// `HIServices.framework/Headers/AXNotificationConstants.h`. It is a `CFSTR`
/// macro rather than an exported symbol, so the literal is the binding.
pub const AX_ANNOUNCEMENT_REQUESTED_NOTIFICATION: &str = "AXAnnouncementRequested";
/// `kAXAnnouncementKey` — where the announcement string lives in the
/// notification's `userInfo`.
pub const AX_ANNOUNCEMENT_KEY: &str = "AXAnnouncementKey";

#[cfg(target_os = "macos")]
type AXObserverCallbackWithInfo = extern "C" fn(
    observer: AXObserverRef,
    element: AXUIElementRef,
    notification: CFStringRef,
    info: CFDictionaryRef,
    refcon: *mut c_void,
);

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXObserverCreateWithInfoCallback(
        application: i32,
        callback: AXObserverCallbackWithInfo,
        out_observer: *mut AXObserverRef,
    ) -> AXError;
    fn AXObserverAddNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
        refcon: *mut c_void,
    ) -> AXError;
    fn AXObserverGetRunLoopSource(observer: AXObserverRef) -> CFRunLoopSourceRef;
}

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRunInMode(mode: CFStringRef, seconds: f64, return_after_source_handled: u8) -> i32;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFStringGetTypeID() -> usize;
}

// ---------------------------------------------------------------------------
// The observer
// ---------------------------------------------------------------------------

/// Announcement strings the C callback has pushed but the caller has not yet
/// drained. The callback runs on the same thread as the run loop it is
/// attached to, so a plain `Vec` behind a raw pointer is sufficient and there
/// is no lock to take on the delivery path.
#[cfg(target_os = "macos")]
struct Collector {
    announcements: Vec<String>,
}

/// The AX callback. Deliberately does nothing but extract the string and push
/// it: normalization, classification and IO all happen on the caller's side of
/// the drain, so a slow consumer cannot stall notification delivery.
#[cfg(target_os = "macos")]
extern "C" fn announcement_callback(
    _observer: AXObserverRef,
    _element: AXUIElementRef,
    notification: CFStringRef,
    info: CFDictionaryRef,
    refcon: *mut c_void,
) {
    if refcon.is_null() || info.is_null() {
        return;
    }

    // One observer could carry more notifications later; check rather than
    // assume this callback only ever sees announcements.
    let name = unsafe { CFString::wrap_under_get_rule(notification) }.to_string();
    if name != AX_ANNOUNCEMENT_REQUESTED_NOTIFICATION {
        return;
    }

    let key = CFString::new(AX_ANNOUNCEMENT_KEY);
    let value = unsafe { CFDictionaryGetValue(info, key.as_CFTypeRef()) };
    if value.is_null() {
        return;
    }
    // `userInfo` is an application-supplied dictionary: a caller that puts a
    // number under the announcement key must not crash the capture.
    if unsafe { CFGetTypeID(value) } != unsafe { CFStringGetTypeID() } {
        return;
    }
    let text = unsafe { CFString::wrap_under_get_rule(value as CFStringRef) }.to_string();

    let collector = unsafe { &mut *(refcon as *mut Collector) };
    collector.announcements.push(text);
}

/// Observe `kAXAnnouncementRequestedNotification` on `pid` for `duration`,
/// handing every announcement to `on_announcement` as it arrives.
///
/// Blocking, and it must be: `CFRunLoopRunInMode` is how AX notifications get
/// delivered at all, so this owns its thread for the length of the capture.
/// Callers run it under `spawn_blocking`.
///
/// The run loop is pumped in short slices rather than entered once, so the
/// deadline is honoured even when no notification ever arrives — a run loop
/// with a source but no traffic would otherwise sit in `CFRunLoopRunInMode`
/// for the whole duration and deliver nothing until it returned.
#[cfg(target_os = "macos")]
pub fn observe_announcements(
    pid: i32,
    duration: Duration,
    mut on_announcement: impl FnMut(String),
) -> Result<usize> {
    let mut collector = Collector {
        announcements: Vec::new(),
    };

    let mut observer: AXObserverRef = std::ptr::null_mut();
    let err = unsafe {
        AXObserverCreateWithInfoCallback(pid, announcement_callback, &mut observer as *mut _)
    };
    if err != 0 || observer.is_null() {
        bail!("{}", observer_error(err, pid));
    }

    let app_element = unsafe { AXUIElementCreateApplication(pid) };
    if app_element.is_null() {
        unsafe { CFRelease(observer as *const c_void) };
        bail!("AXUIElementCreateApplication({pid}) returned null");
    }

    let notification = CFString::new(AX_ANNOUNCEMENT_REQUESTED_NOTIFICATION);
    let err = unsafe {
        AXObserverAddNotification(
            observer,
            app_element,
            notification.as_concrete_TypeRef(),
            &mut collector as *mut Collector as *mut c_void,
        )
    };
    if err != 0 {
        unsafe {
            CFRelease(app_element as *const c_void);
            CFRelease(observer as *const c_void);
        }
        bail!("{}", observer_error(err, pid));
    }

    let mode = CFString::new("kCFRunLoopDefaultMode");
    let source = unsafe { AXObserverGetRunLoopSource(observer) };
    let run_loop = unsafe { CFRunLoopGetCurrent() };
    unsafe { CFRunLoopAddSource(run_loop, source, mode.as_concrete_TypeRef()) };

    let deadline = Instant::now() + duration;
    let mut total = 0usize;
    while Instant::now() < deadline {
        unsafe { CFRunLoopRunInMode(mode.as_concrete_TypeRef(), 0.25, 0) };
        for text in collector.announcements.drain(..) {
            total += 1;
            on_announcement(text);
        }
    }

    unsafe {
        CFRunLoopRemoveSource(run_loop, source, mode.as_concrete_TypeRef());
        CFRelease(app_element as *const c_void);
        CFRelease(observer as *const c_void);
    }

    Ok(total)
}

/// Turn an `AXError` from observer setup into a message that names the actual
/// cause, because the two failures that matter here look identical from the
/// outside (nothing is captured) and have completely different fixes.
#[cfg(target_os = "macos")]
fn observer_error(err: AXError, pid: i32) -> String {
    match err {
        AX_ERROR_API_DISABLED => format!(
            "this process holds no Accessibility grant, so it cannot observe announcements \
             from pid {pid} (AXError {err}). On the managed executor image the grant is \
             issued to the signed bundle identity, which means the capture has to run \
             through the isolated-session dispatch rather than straight off an SSH shell."
        ),
        AX_ERROR_NOTIFICATION_UNSUPPORTED => format!(
            "pid {pid} does not publish {AX_ANNOUNCEMENT_REQUESTED_NOTIFICATION} \
             (AXError {err}); it is not an accessibility-enabled application"
        ),
        other => format!("could not observe announcements from pid {pid} (AXError {other})"),
    }
}

/// Resolve `--app` to a pid the observer can attach to.
#[cfg(target_os = "macos")]
pub fn resolve_app_pid(app: &str) -> Result<i32> {
    super::macos_substrate::resolve_running_app(app)
        .map(|running| running.pid)
        .with_context(|| format!("resolve the announcement capture target '{app}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The normalization contract the public schema depends on.
    ///
    /// Verified non-vacuous by replacing the predicate with
    /// `c.is_whitespace()` alone: the control-character cases fail with the
    /// `\u{1}` still embedded in the text.
    #[test]
    #[serial_test::parallel(env)]
    fn announcements_normalize_control_characters_and_whitespace_runs() {
        assert_eq!(
            normalize_announcement("Status:  Saved"),
            "Status: Saved",
            "a run of spaces has to collapse to one"
        );
        assert_eq!(
            normalize_announcement("Status:\n\tSaved"),
            "Status: Saved",
            "newlines and tabs are separators, not text"
        );
        assert_eq!(
            normalize_announcement("Status:\u{1} Saved"),
            "Status: Saved",
            "a C0 control character is a separator, exactly as on the provider path"
        );
        assert_eq!(
            normalize_announcement("  leading and trailing  "),
            "leading and trailing",
            "the result is trimmed"
        );
        assert_eq!(
            normalize_announcement("\u{1}\u{2}"),
            "",
            "an announcement that is nothing but control characters normalizes away"
        );
        assert_eq!(normalize_announcement(""), "");
    }

    /// The three taps have to classify identically; this pins the Rust one
    /// against the precedence the other two encode.
    ///
    /// Verified non-vacuous by swapping the `alert` and `state` arms: the
    /// "Alert: the selected row was deleted" case fails with
    /// `left: State, right: Alert`.
    #[test]
    #[serial_test::parallel(env)]
    fn announcement_kinds_match_the_shared_classifier_precedence() {
        assert_eq!(
            classify_kind("Alert: changes were saved"),
            SpeechEventKind::Alert
        );
        assert_eq!(classify_kind("Row selected"), SpeechEventKind::State);
        assert_eq!(classify_kind("Login button"), SpeechEventKind::Label);
        assert_eq!(
            classify_kind("Agent Harbor speech tap online"),
            SpeechEventKind::Announcement
        );

        // Precedence, not just membership: every one of these matches two word
        // lists at once, and the earlier list has to win.
        assert_eq!(
            classify_kind("Alert: the selected row was deleted"),
            SpeechEventKind::Alert,
            "alert outranks state"
        );
        assert_eq!(
            classify_kind("Warning button"),
            SpeechEventKind::Alert,
            "alert outranks label"
        );
        assert_eq!(
            classify_kind("Selected button"),
            SpeechEventKind::State,
            "state outranks label"
        );

        // Case folding, because announcements are localized human strings.
        assert_eq!(classify_kind("ERROR: disk full"), SpeechEventKind::Alert);
    }

    /// The notification and info-key names are `CFSTR` macros in the SDK, not
    /// exported symbols, so the string literals *are* the binding: nothing at
    /// link time would notice a typo, and the capture would simply never fire.
    #[test]
    #[serial_test::parallel(env)]
    fn the_ax_notification_constants_match_the_sdk_spelling() {
        assert_eq!(
            AX_ANNOUNCEMENT_REQUESTED_NOTIFICATION, "AXAnnouncementRequested",
            "kAXAnnouncementRequestedNotification in AXNotificationConstants.h"
        );
        assert_eq!(
            AX_ANNOUNCEMENT_KEY, "AXAnnouncementKey",
            "kAXAnnouncementKey in AXNotificationConstants.h"
        );
    }
}
