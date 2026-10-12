// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OS notifications for feedback requests announced on the tray channel
//! (specs/Communication-Channels.md "Tray Channel"). Clicking one opens the
//! request through the handler given to [`install`].
//!
//! macOS posts through UNUserNotificationCenter, which needs the process to
//! be an app bundle: Tier 1 ships as `Agent Harbor Background Process.app`
//! inside the Agent Harbor app (specs/Auto-Daemonization.md §_Tier 1_). A bare
//! development binary has no bundle identity, so it posts nothing. Linux
//! uses the freedesktop notification service and Windows WinRT toasts.

use std::sync::OnceLock;

static OPEN_HANDLER: OnceLock<fn(&str)> = OnceLock::new();

/// Set up notification delivery. Call once, on the main thread, with the
/// handler that opens a clicked notification's link.
pub fn install(open: fn(&str)) {
    let _ = OPEN_HANDLER.set(open);
    #[cfg(target_os = "macos")]
    macos::install();
}

/// Post a notification; clicking it opens `link` when given.
pub fn post(title: &str, body: &str, link: Option<String>) {
    #[cfg(target_os = "macos")]
    macos::post(title, body, link);
    #[cfg(not(target_os = "macos"))]
    portable::post(title, body, link);
}

fn open_clicked(link: &str) {
    if let Some(open) = OPEN_HANDLER.get() {
        open(link);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use block2::RcBlock;
    use objc2::{
        AllocAnyThread, define_class, msg_send,
        rc::Retained,
        runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject},
    };
    use objc2_foundation::{NSBundle, NSDictionary, NSError, NSString, NSUUID};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNNotification, UNNotificationDefaultActionIdentifier,
        UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
        UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
    };

    use crate::write_diagnostic;

    /// `userInfo` key carrying the link a click opens.
    const LINK_KEY: &str = "link";

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "AHTier1NotificationDelegate"]
        struct NotificationDelegate;

        unsafe impl NSObjectProtocol for NotificationDelegate {}

        unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
            // Tier 1 counts as frontmost while the launcher is open; show
            // the banner anyway.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                completion.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                completion: &block2::DynBlock<dyn Fn()>,
            ) {
                // SAFETY: an immutable framework constant.
                let default_action = unsafe { UNNotificationDefaultActionIdentifier };
                if &*response.actionIdentifier() == default_action {
                    if let Some(link) = link_of(response) {
                        super::open_clicked(&link);
                    }
                }
                completion.call(());
            }
        }
    );

    impl NotificationDelegate {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(());
            // SAFETY: NSObject's designated initializer.
            unsafe { msg_send![super(this), init] }
        }
    }

    fn link_of(response: &UNNotificationResponse) -> Option<String> {
        let user_info = response.notification().request().content().userInfo();
        let key = NSString::from_str(LINK_KEY);
        let value = user_info.objectForKey(&key)?;
        value.downcast::<NSString>().ok().map(|link| link.to_string())
    }

    /// Whether the process runs from an app bundle; UNUserNotificationCenter
    /// raises an exception otherwise.
    fn bundled() -> bool {
        let bundle = NSBundle::mainBundle();
        bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSRegisterURL(url: *const std::ffi::c_void, update: u8) -> i32;
    }

    /// Register this bundle with Launch Services. Notification permission is
    /// keyed to a registered bundle: one started straight from its
    /// executable (as the app and the login item do) before Launch Services
    /// has seen it is denied without a prompt.
    fn register_bundle() {
        let url = NSBundle::mainBundle().bundleURL();
        // SAFETY: NSURL is toll-free bridged to CFURLRef and outlives the call.
        let status = unsafe { LSRegisterURL(Retained::as_ptr(&url).cast(), 1) };
        if status != 0 {
            write_diagnostic(format_args!(
                "ah-tier1 could not register its bundle with Launch Services ({status})"
            ));
        }
    }

    pub(super) fn install() {
        if !bundled() {
            write_diagnostic(format_args!(
                "ah-tier1 is not running from Agent Harbor Background Process.app; \
                 notifications are off"
            ));
            return;
        }
        register_bundle();
        let center = UNUserNotificationCenter::currentNotificationCenter();
        // The center holds its delegate weakly and Tier 1 needs it for the
        // whole run, so it is never released.
        let delegate = NotificationDelegate::new();
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        std::mem::forget(delegate);
    }

    pub(super) fn post(title: &str, body: &str, link: Option<String>) {
        if !bundled() {
            return;
        }
        let (title, body) = (title.to_owned(), body.to_owned());
        let center = UNUserNotificationCenter::currentNotificationCenter();
        // Asks the user once; afterwards answers from their setting.
        let on_authorized = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            if !granted.as_bool() {
                // SAFETY: the framework passes nil or a valid NSError.
                let reason = unsafe { error.as_ref() }
                    .map(|error| error.localizedDescription().to_string())
                    .unwrap_or_else(|| "turned off in System Settings".to_owned());
                write_diagnostic(format_args!(
                    "ah-tier1 notifications are not allowed: {reason}"
                ));
                return;
            }
            add_request(&title, &body, link.as_deref());
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &on_authorized,
        );
    }

    fn add_request(title: &str, body: &str, link: Option<&str>) {
        let content = objc2_user_notifications::UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        if let Some(link) = link {
            let user_info = NSDictionary::<NSString, NSString>::from_slices(
                &[&*NSString::from_str(LINK_KEY)],
                &[&*NSString::from_str(link)],
            );
            // SAFETY: `userInfo` is an untyped property-list dictionary;
            // string keys and values are valid in it.
            unsafe {
                let untyped = &*(Retained::as_ptr(&user_info).cast::<NSDictionary>());
                content.setUserInfo(untyped);
            }
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSUUID::UUID().UUIDString(),
            &content,
            None,
        );
        let on_added = RcBlock::new(|error: *mut NSError| {
            // SAFETY: the framework passes nil or a valid NSError.
            if let Some(error) = unsafe { error.as_ref() } {
                write_diagnostic(format_args!(
                    "ah-tier1 could not post a notification: {}",
                    error.localizedDescription()
                ));
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&on_added));
    }
}

#[cfg(not(target_os = "macos"))]
mod portable {
    use notify_rust::Notification;

    use crate::write_diagnostic;

    pub(super) fn post(title: &str, body: &str, link: Option<String>) {
        let mut notification = Notification::new();
        notification.summary(title).body(body).appname("Agent Harbor");
        // freedesktop and WinRT report a body click only through an action
        // named "default".
        if link.is_some() {
            notification.action("default", "Open");
        }
        // A toast under an AppUserModelID no shortcut registers is dropped,
        // so the app's id is only used once the app has announced itself.
        #[cfg(windows)]
        if crate::full_app_binary().is_some() {
            notification.app_id(crate::FULL_APP_ID);
        }

        // Waiting for the click blocks (on D-Bus or the toast's events), so
        // each notification gets its own thread.
        let spawned =
            std::thread::Builder::new()
                .name("ah-tier1-notification".to_owned())
                .spawn(move || match notification.show() {
                    Ok(handle) => handle.wait_for_action(|action| {
                        if action == "default" {
                            if let Some(link) = link.as_deref() {
                                super::open_clicked(link);
                            }
                        }
                    }),
                    Err(err) => write_diagnostic(format_args!(
                        "ah-tier1 could not post a notification: {err}"
                    )),
                });
        if let Err(err) = spawned {
            write_diagnostic(format_args!(
                "ah-tier1 could not post a notification: {err}"
            ));
        }
    }
}
