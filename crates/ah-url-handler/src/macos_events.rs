// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS delivers a link to the helper bundle as an Apple event
//! (`kAEGetURL`), not as an argument (`specs/Handling-AH-URL-Scheme.md`
//! AUL-AREQ6). The handler started from the bundle runs a minimal
//! `NSApplication` whose delegate receives the links in
//! `application:openURLs:`, hands each to `handle`, and quits. It shows no
//! Dock icon (`LSUIElement`, and the prohibited activation policy) and quits
//! by itself when no link arrives within ten seconds.
//!
//! Reference: `NSApplicationDelegate.application(_:open:)`
//! (<https://developer.apple.com/documentation/appkit/nsapplicationdelegate/application(_:open:)-1g1qo>).

use std::sync::OnceLock;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSURL};

/// What runs for each link; set once, before the application runs.
static HANDLE: OnceLock<fn(&str)> = OnceLock::new();

/// How long the bundle waits for a link before it quits.
const NO_LINK_TIMEOUT: Duration = Duration::from_secs(10);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AHURLHandlerDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(application:openURLs:))]
        fn application_open_urls(&self, application: &NSApplication, urls: &NSArray<NSURL>) {
            for url in urls.iter() {
                if let (Some(text), Some(handle)) = (url.absoluteString(), HANDLE.get()) {
                    handle(&text.to_string());
                }
            }
            application.terminate(None);
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: `NSObject`'s designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Run the application until the links that started it are handled by
/// `handle`, or until [`NO_LINK_TIMEOUT`] passes with none.
pub fn run(handle: fn(&str)) {
    let _ = HANDLE.set(handle);
    let Some(mtm) = MainThreadMarker::new() else {
        // Not the main thread: there is no application to run.
        return;
    };
    std::thread::spawn(|| {
        std::thread::sleep(NO_LINK_TIMEOUT);
        std::process::exit(0);
    });
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let delegate = Delegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}
