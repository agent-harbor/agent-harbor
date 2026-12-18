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
//!
//! `read_back` (Linux only) shows the read-back of an always-on request
//! with typed actions whose sender it verifies and inspects.

use std::sync::OnceLock;

static OPEN_HANDLER: OnceLock<fn(&str)> = OnceLock::new();

/// Set up notification delivery. Call once, on the main thread, with the
/// handler that opens a clicked notification's link.
pub fn install(open: fn(&str)) {
    let _ = OPEN_HANDLER.set(open);
    #[cfg(target_os = "macos")]
    macos::install();
}

/// Post a notification with no action whose body is plain text: on Linux,
/// where servers interpret a markup subset in the body, `<`, `&` and `>`
/// are escaped so the text shows as written.
pub fn post_plain(title: &str, body: &str) {
    #[cfg(target_os = "linux")]
    let body = escape_markup(body);
    #[cfg(target_os = "linux")]
    let body = body.as_str();
    post(title, body, None);
}

/// Escape a notification body for a server that interprets the markup
/// subset of the notification spec, so `<b>` or `&amp;` shows as typed
/// (https://specifications.freedesktop.org/notification-spec/latest/markup.html).
#[cfg(target_os = "linux")]
fn escape_markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(c),
        }
    }
    escaped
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
                "ah-background could not register its bundle with Launch Services ({status})"
            ));
        }
    }

    pub(super) fn install() {
        if !bundled() {
            write_diagnostic(format_args!(
                "ah-background is not running from Agent Harbor Background Process.app; \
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
                    "ah-background notifications are not allowed: {reason}"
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
                    "ah-background could not post a notification: {}",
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
        let spawned = std::thread::Builder::new()
            .name("ah-background-notification".to_owned())
            .spawn(move || match notification.show() {
                Ok(handle) => handle.wait_for_action(|action| {
                    if action == "default" {
                        if let Some(link) = link.as_deref() {
                            super::open_clicked(link);
                        }
                    }
                }),
                Err(err) => write_diagnostic(format_args!(
                    "ah-background could not post a notification: {err}"
                )),
            });
        if let Err(err) = spawned {
            write_diagnostic(format_args!(
                "ah-background could not post a notification: {err}"
            ));
        }
    }
}

/// The read-back of an always-on request as a freedesktop notification with
/// typed "Cancel", "Edit" and "Run task" actions
/// (`crate::voice_confirm::ReadBackPresenter`'s Linux path).
///
/// It is shown only by a server on the allowlist ([`is_allowlisted_server`]),
/// whose name owner's executable is checked too (GNOME Shell's, for the one
/// candidate). **The shipped allowlist is empty**: no server gets the
/// read-back until the nixosTest `ah-voice-read-back-desktop-test` has run
/// (under the VM isolation unit) and shown a server's action path to be
/// sound; that run gates any entry. Until then every read-back goes to the
/// launcher's confirm view, or is refused where that view cannot report a
/// person. A server that is not checked could hand our action keys to
/// another program (a control interface such as KDE Plasma's
/// `InvokeAction`, `makoctl invoke`, `dunstctl action`, or a notification
/// list a sandboxed app can read), which could then press "Run task"
/// through the server itself.
///
/// An answer is taken only when all of these hold:
///
/// - It is an `ActionInvoked` signal from the server that showed the
///   notification: that server's unique bus name is looked up before the
///   notification is sent, the `Notify` reply must come from it, and the
///   signal subscription and every signal are checked against it. The bus
///   daemon sets the sender of every message, so another session-bus peer
///   cannot answer for the server. notify-rust's own `wait_for_action`
///   accepts an `ActionInvoked` from any peer, which is why this does not
///   use it.
/// - It names the id of this notification.
/// - Its action key carries this read-back's nonce (`<action>:<nonce>`).
///   Another client that replaces this notification by id cannot give its
///   buttons this read-back's keys without the nonce.
///
/// A "Run task" is then attested as a relayed activation from the sender
/// that `PeerProcess::inspect` finds for the signal's own sender (the bus
/// daemon reports its process id), on this session's display server
/// (`crate::voice_confirm::AnswerRoute::run_from_relay`). Only an
/// unsandboxed sender on a Wayland session counts as a person's; on X11 the
/// notification is not offered at all. A "Run task" that does not confirm
/// leaves the read-back pending: the notification is resident, so it stays
/// on screen for the person's own click.
///
/// A "Run task" that arrives sooner than [`NOTIFICATION_ARMING_DELAY`] after
/// the notification was shown is ignored, as the launcher's confirm view
/// ignores an early press: a click baited onto the spot where the
/// notification appears confirms nothing.
///
/// A dismissal of the notification ends the read-back at once.
///
/// https://specifications.freedesktop.org/notification-spec/latest/protocol.html,
/// https://dbus.freedesktop.org/doc/dbus-specification.html#message-bus-routing
#[cfg(target_os = "linux")]
pub(crate) mod read_back {
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use ah_voice::PeerProcess;
    use zbus::{
        MatchRule,
        blocking::{Connection, MessageIterator},
        message::Type,
        zvariant::Value,
    };

    use crate::voice_confirm::{AnswerOutcome, AnswerRoute, Presentation, ReadBack};
    use crate::write_diagnostic;

    const SERVER: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    const BUS: &str = "org.freedesktop.DBus";
    const BUS_PATH: &str = "/org/freedesktop/DBus";
    const RUN: &str = "agent-harbor-run-task";
    const EDIT: &str = "agent-harbor-edit";
    const CANCEL: &str = "agent-harbor-cancel";

    /// The executable names GNOME Shell runs under: its own, and the name
    /// Nix wrappers give the real binary.
    const GNOME_SHELL_EXECUTABLES: &[&str] = &["gnome-shell", ".gnome-shell-wrapped"];

    /// How long after the notification is shown its "Run task" stays
    /// unarmed: an `ActionInvoked` for it that arrives sooner is ignored
    /// (as the launcher's confirm view's `READ_BACK_ARMING_DELAY`).
    pub(crate) const NOTIFICATION_ARMING_DELAY: Duration = Duration::from_secs(1);

    /// Show `read_back` on the session bus and route its verified answers
    /// through `route`.
    pub(crate) fn show(read_back: &ReadBack, route: AnswerRoute) -> anyhow::Result<Presentation> {
        show_on(
            Connection::session()?,
            read_back,
            route,
            ALLOWLISTED_SERVERS,
            Some(GNOME_SHELL_EXECUTABLES),
            NOTIFICATION_ARMING_DELAY,
        )
    }

    /// [`show`] on a given bus connection, to a server on `allowlist`.
    /// `owner_executables`, when given, are the executable names the
    /// server's process must run; a "Run task" sooner than `arming` after the
    /// notification is shown is ignored.
    fn show_on(
        connection: Connection,
        read_back: &ReadBack,
        route: AnswerRoute,
        allowlist: &[(&str, &str)],
        owner_executables: Option<&[&str]>,
        arming: Duration,
    ) -> anyhow::Result<Presentation> {
        // Also starts a D-Bus-activated server, so it has an owner below.
        let capabilities: Vec<String> = connection
            .call_method(Some(SERVER), PATH, Some(SERVER), "GetCapabilities", &())?
            .body()
            .deserialize()?;
        if !capabilities.iter().any(|capability| capability == "actions") {
            return Ok(Presentation::Unverifiable(
                "the notification server shows no action buttons",
            ));
        }
        let (name, vendor, _, _): (String, String, String, String) = connection
            .call_method(
                Some(SERVER),
                PATH,
                Some(SERVER),
                "GetServerInformation",
                &(),
            )?
            .body()
            .deserialize()?;
        if !is_allowlisted_server(allowlist, &name, &vendor) {
            return Ok(Presentation::Unverifiable(
                "the notification server is not one whose action path has been checked",
            ));
        }
        let owner: String = connection
            .call_method(Some(BUS), BUS_PATH, Some(BUS), "GetNameOwner", &(SERVER,))?
            .body()
            .deserialize()?;
        // The strings above are the server's own claim; its process is not.
        if let Some(executables) = owner_executables {
            let pid = connection_pid(&connection, &owner)?;
            if !process_runs(pid, executables) {
                return Ok(Presentation::Unverifiable(
                    "the notification server's process is not GNOME Shell",
                ));
            }
        }
        // Subscribed before the notification exists, so no answer is missed.
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(owner.as_str())?
            .path(PATH)?
            .interface(SERVER)?
            .build();
        let signals = MessageIterator::for_match_rule(rule, &connection, Some(16))?;

        let markup = capabilities.iter().any(|capability| capability == "body-markup");
        let body = if markup {
            super::escape_markup(&read_back.body)
        } else {
            read_back.body.clone()
        };
        let nonce = read_back.nonce.clone();
        let actions = read_back_actions(&nonce);
        let actions: Vec<&str> = actions.iter().map(String::as_str).collect();
        // Critical: the server keeps it on screen until it is answered or
        // withdrawn at the deadline. Resident: an action does not remove it,
        // so a "Run task" that does not confirm leaves it to be clicked
        // again.
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("urgency", Value::U8(2));
        hints.insert("resident", Value::Bool(true));
        let timeout_ms = i32::try_from(read_back.ttl.as_millis()).unwrap_or(i32::MAX);
        let reply = connection.call_method(
            Some(SERVER),
            PATH,
            Some(SERVER),
            "Notify",
            &(
                "Agent Harbor",
                0_u32,
                "",
                read_back.title.as_str(),
                body.as_str(),
                &actions[..],
                hints,
                timeout_ms,
            ),
        )?;
        let id: u32 = reply.body().deserialize()?;
        // On screen from now: "Run task" arms `arming` later.
        let shown_at = Instant::now();
        let replied_by = reply.header().sender().map(|name| name.as_str().to_owned());
        if replied_by.as_deref() != Some(owner.as_str()) {
            close(&connection, &owner, id);
            return Ok(Presentation::Unverifiable(
                "the notification server's identity could not be verified",
            ));
        }

        let listener_owner = owner.clone();
        let listener_connection = connection.clone();
        let spawned = std::thread::Builder::new().name("ah-background-read-back".to_owned()).spawn(
            move || {
                for message in signals {
                    let Ok(message) = message else {
                        break;
                    };
                    let header = message.header();
                    let sender = header.sender().map(|name| name.as_str().to_owned());
                    if sender.as_deref() != Some(listener_owner.as_str()) {
                        continue;
                    }
                    let outcome = match header.member().map(|member| member.as_str()) {
                        Some("ActionInvoked") => {
                            let Ok((shown, key)) = message.body().deserialize::<(u32, String)>()
                            else {
                                continue;
                            };
                            let Some(action) = verified_action(
                                &listener_owner,
                                sender.as_deref(),
                                id,
                                shown,
                                &key,
                                &nonce,
                            ) else {
                                continue;
                            };
                            match action {
                                // Too soon after the notification appeared:
                                // counts for nothing.
                                Action::Run if shown_at.elapsed() < arming => continue,
                                Action::Run => {
                                    match inspect_sender(&listener_connection, &listener_owner) {
                                        Some(peer) => route.run_from_relay(&nonce, &peer),
                                        // Whose click it was is not known: it
                                        // counts for nothing.
                                        None => continue,
                                    }
                                }
                                Action::Edit => route.edit(&nonce),
                                Action::Cancel => route.cancel(&nonce),
                            }
                        }
                        Some("NotificationClosed") => {
                            let closed = message.body().deserialize::<(u32, u32)>();
                            if !matches!(closed, Ok((closed_id, _)) if closed_id == id) {
                                continue;
                            }
                            // Dismissed, expired or withdrawn: the read-back
                            // ends now, so the listener does not wait out its
                            // deadline.
                            route.cancel(&nonce);
                            break;
                        }
                        _ => continue,
                    };
                    // A read-back that is over takes no more answers.
                    if outcome == AnswerOutcome::Unknown || outcome == AnswerOutcome::Expired {
                        break;
                    }
                }
            },
        );
        if let Err(err) = spawned {
            close(&connection, &owner, id);
            return Err(err.into());
        }
        let closing = connection.clone();
        Ok(Presentation::Shown {
            close: Box::new(move || close(&closing, &owner, id)),
            note: Box::new(|note| {
                write_diagnostic(format_args!("ah-background read-back: {note}"));
                super::post_plain("Agent Harbor has not run that yet", note);
            }),
        })
    }

    /// The process id the bus daemon reports for `name`
    /// (`GetConnectionUnixProcessID`).
    fn connection_pid(connection: &Connection, name: &str) -> anyhow::Result<u32> {
        Ok(connection
            .call_method(
                Some(BUS),
                BUS_PATH,
                Some(BUS),
                "GetConnectionUnixProcessID",
                &(name,),
            )?
            .body()
            .deserialize()?)
    }

    /// The sender of a "Run task", inspected through `/proc` from the
    /// process id the bus daemon reports for it. The id is read again after
    /// the inspection: when the connection is gone or names another process,
    /// the inspection may have read a reused id, and the click counts for
    /// nothing (`None`).
    fn inspect_sender(connection: &Connection, sender: &str) -> Option<PeerProcess> {
        let pid = connection_pid(connection, sender).ok()?;
        let peer = PeerProcess::inspect(pid);
        let still = connection_pid(connection, sender).ok()?;
        (still == pid).then_some(peer)
    }

    /// Whether process `pid` runs one of `executables` (its `/proc/<pid>/exe`
    /// file name).
    fn process_runs(pid: u32, executables: &[&str]) -> bool {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .is_some_and(|exe| executable_is_one_of(&exe, executables))
    }

    /// Whether the executable at `exe` (a `/proc/<pid>/exe` link target) has
    /// exactly one of the file names `executables`.
    fn executable_is_one_of(exe: &Path, executables: &[&str]) -> bool {
        exe.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| executables.contains(&name))
    }

    /// The `Notify` actions of the read-back with this nonce: key and label
    /// pairs, "Cancel" first and "Run task" last, and no `default` key, so a
    /// click on the body is no answer.
    fn read_back_actions(nonce: &str) -> Vec<String> {
        vec![
            action_key(CANCEL, nonce),
            "Cancel".to_owned(),
            action_key(EDIT, nonce),
            "Edit".to_owned(),
            action_key(RUN, nonce),
            "Run task".to_owned(),
        ]
    }

    /// Withdraw the notification, which also ends its signal listener.
    fn close(conn: &Connection, owner: &str, id: u32) {
        let _ = conn.call_method(Some(owner), PATH, Some(SERVER), "CloseNotification", &(id,));
    }

    /// The key of an action of the read-back with this nonce.
    fn action_key(action: &str, nonce: &str) -> String {
        format!("{action}:{nonce}")
    }

    /// The notification servers whose action path has been checked, as
    /// `GetServerInformation` names them: `(name, vendor)`. **Empty**: no
    /// server's action path has been checked yet, so none gets the read-back.
    ///
    /// The one candidate is GNOME Shell's notification daemon
    /// (js/ui/notificationDaemon.js), `("gnome-shell", "GNOME")`, expected to
    /// emit `ActionInvoked` only for a click on a button of a notification it
    /// shows, to offer no D-Bus call that lists notifications or invokes an
    /// action for another client, and to replace a notification's buttons
    /// with the replacing client's. The nixosTest
    /// `ah-voice-read-back-desktop-test` checks that; it must have run, under
    /// the VM isolation unit, before any entry is added here.
    const ALLOWLISTED_SERVERS: &[(&str, &str)] = &[];

    /// The shipped allowlist, for tests elsewhere in the crate that pin it.
    #[cfg(test)]
    pub(crate) fn shipped_allowlist() -> &'static [(&'static str, &'static str)] {
        ALLOWLISTED_SERVERS
    }

    /// Whether the server is on `allowlist`: exactly, so a server that only
    /// resembles one is refused.
    fn is_allowlisted_server(allowlist: &[(&str, &str)], name: &str, vendor: &str) -> bool {
        allowlist.contains(&(name, vendor))
    }

    /// An action of a read-back's notification.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Action {
        Run,
        Edit,
        Cancel,
    }

    /// The action an `ActionInvoked(shown, key)` signal from `sender` gives
    /// the notification `id` that `owner` showed for the read-back with
    /// `nonce`, if any. A signal from any other peer, for another
    /// notification, with another read-back's key, or with the `default` key
    /// (a click on the body) gives none.
    fn verified_action(
        owner: &str,
        sender: Option<&str>,
        id: u32,
        shown: u32,
        key: &str,
        nonce: &str,
    ) -> Option<Action> {
        if sender != Some(owner) || shown != id {
            return None;
        }
        let (action, key_nonce) = key.split_once(':')?;
        if key_nonce != nonce {
            return None;
        }
        match action {
            RUN => Some(Action::Run),
            EDIT => Some(Action::Edit),
            CANCEL => Some(Action::Cancel),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::voice_confirm::tests::{TestLog, no_automation};
        use crate::voice_confirm::{PendingReadBacks, ReadBackAnswer};
        use std::process::{Child, Command};
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::{Duration, Instant};
        use zbus::{blocking::connection::Builder, zvariant::OwnedValue};

        const SERVER_NAME: &str = ":1.42";
        const NONCE: &str = "0123456789abcdef0123456789abcdef";

        /// An allowlist with the one candidate on it, to exercise the
        /// mechanism; the shipped [`ALLOWLISTED_SERVERS`] is empty.
        const GNOME_FOR_TEST: &[(&str, &str)] = &[("gnome-shell", "GNOME")];

        fn answer(sender: Option<&str>, shown: u32, key: &str) -> Option<Action> {
            verified_action(SERVER_NAME, sender, 7, shown, key, NONCE)
        }

        /// Only "Cancel", "Edit" and "Run task" from the server that showed
        /// the notification, for this notification and carrying this
        /// read-back's nonce, answer it.
        /// Falsifying mutations: drop the `sender != Some(owner)` check,
        /// drop the `shown != id` check, drop the `key_nonce != nonce` check,
        /// or map the `default` key (a body click) to `Run`.
        #[test]
        fn only_this_read_backs_typed_action_from_the_showing_server_answers() {
            let mut log =
                TestLog::new("only_this_read_backs_typed_action_from_the_showing_server_answers");
            let run = action_key(RUN, NONCE);
            let other_nonce = action_key(RUN, "fedcba9876543210fedcba9876543210");
            let outcomes = [
                answer(Some(SERVER_NAME), 7, &run),
                answer(Some(":1.99"), 7, &run),
                answer(None, 7, &run),
                answer(Some(SERVER_NAME), 8, &run),
                answer(Some(SERVER_NAME), 7, "default"),
                answer(Some(SERVER_NAME), 7, RUN),
                answer(Some(SERVER_NAME), 7, &other_nonce),
                answer(Some(SERVER_NAME), 7, &action_key(EDIT, NONCE)),
                answer(Some(SERVER_NAME), 7, &action_key(CANCEL, NONCE)),
            ];
            log.write(format!("outcomes={outcomes:?}"));
            assert_eq!(
                outcomes,
                [
                    Some(Action::Run),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(Action::Edit),
                    Some(Action::Cancel),
                ]
            );
        }

        /// The shipped allowlist gives the read-back to no server, GNOME
        /// Shell included. With the candidate on a test allowlist, only it
        /// gets the read-back; mako, dunst, KDE Plasma, an unknown server and
        /// near misses do not.
        /// Falsifying mutations: put any server on `ALLOWLISTED_SERVERS`
        /// (`shipped` is then not all false); make `is_allowlisted_server`
        /// return true, ignore its `allowlist` argument, or compare
        /// case-insensitively or by prefix.
        #[test]
        fn only_an_allowlisted_notification_server_gets_the_read_back() {
            let mut log =
                TestLog::new("only_an_allowlisted_notification_server_gets_the_read_back");
            let servers = [
                ("gnome-shell", "GNOME"),
                ("mako", "emersion"),
                ("dunst", "knopwob"),
                ("Plasma", "KDE"),
                ("notify-osd", "Canonical Ltd"),
                ("", ""),
                ("Gnome-Shell", "GNOME"),
                ("gnome-shell-fake", "GNOME"),
                ("gnome-shell", "GNOME Foundation"),
            ];
            let shipped: Vec<bool> = servers
                .iter()
                .map(|(name, vendor)| is_allowlisted_server(ALLOWLISTED_SERVERS, name, vendor))
                .collect();
            let allowed: Vec<bool> = servers
                .iter()
                .map(|(name, vendor)| is_allowlisted_server(GNOME_FOR_TEST, name, vendor))
                .collect();
            log.write(format!(
                "servers={servers:?} shipped={shipped:?} allowed={allowed:?}"
            ));
            assert_eq!(shipped, [false; 9]);
            assert_eq!(
                allowed,
                [true, false, false, false, false, false, false, false, false]
            );
        }

        /// The server's process is checked by its executable, not by what
        /// it says: this test process runs its own executable, not GNOME
        /// Shell's.
        /// Falsifying mutation: make `process_runs` return true, or compare
        /// the whole path instead of the file name (this process's own
        /// name then fails).
        #[test]
        fn the_servers_process_is_checked_by_its_executable() {
            let mut log = TestLog::new("the_servers_process_is_checked_by_its_executable");
            let pid = std::process::id();
            let own = std::env::current_exe().expect("this test's executable");
            let own = own.file_name().and_then(|name| name.to_str()).expect("a name").to_owned();
            let as_itself = process_runs(pid, &[own.as_str()]);
            let as_gnome_shell = process_runs(pid, GNOME_SHELL_EXECUTABLES);
            log.write(format!(
                "own={own} as_itself={as_itself} as_gnome_shell={as_gnome_shell}"
            ));
            assert!(as_itself);
            assert!(!as_gnome_shell);
        }

        /// The owner check accepts GNOME Shell's executable names, as
        /// `/proc/<pid>/exe` shows them (the distribution's binary and Nix's
        /// wrapped one), and refuses every other name, including near misses
        /// and a deleted binary.
        /// Falsifying mutations: make `executable_is_one_of` return true,
        /// compare by prefix or substring (`gnome-shell-fake` and
        /// `gnome-shell (deleted)` then pass), compare the whole path (the
        /// Nix store path then fails), or drop `.gnome-shell-wrapped` from
        /// `GNOME_SHELL_EXECUTABLES`.
        #[test]
        fn only_gnome_shells_executable_names_pass_the_owner_check() {
            let mut log = TestLog::new("only_gnome_shells_executable_names_pass_the_owner_check");
            let exes = [
                ("/usr/bin/gnome-shell", true),
                (
                    "/nix/store/0123abcd-gnome-shell-46.0/bin/.gnome-shell-wrapped",
                    true,
                ),
                ("/usr/bin/gnome-shell-fake", false),
                ("/tmp/gnome-shell.sh", false),
                ("/usr/bin/gnome-shell (deleted)", false),
                ("/usr/bin/mako", false),
                ("/usr/bin/plasmashell", false),
                ("/usr/bin/Gnome-Shell", false),
                ("/usr/bin/.gnome-shell-wrapped-x", false),
                ("/", false),
            ];
            let checked: Vec<(&str, bool)> = exes
                .iter()
                .map(|(exe, _)| {
                    (
                        *exe,
                        executable_is_one_of(Path::new(exe), GNOME_SHELL_EXECUTABLES),
                    )
                })
                .collect();
            log.write(format!("checked={checked:?}"));
            assert_eq!(checked, exes);
        }

        /// A server that interprets markup shows the command as typed.
        /// Falsifying mutation: drop an arm of `escape_markup`.
        #[test]
        fn markup_in_a_command_is_shown_as_typed() {
            let mut log = TestLog::new("markup_in_a_command_is_shown_as_typed");
            let escaped = super::super::escape_markup("delete <b>all</b> & say &amp;");
            log.write(format!("escaped={escaped}"));
            assert_eq!(escaped, "delete &lt;b&gt;all&lt;/b&gt; &amp; say &amp;amp;");
        }

        /// One shown notification: the sender of the `Notify` call and its
        /// action keys and labels, in order.
        type Shown = (String, Vec<String>);

        /// The notifications a stub server has shown, by id.
        #[derive(Clone, Default)]
        struct ShownNotifications(Arc<Mutex<HashMap<u32, Shown>>>);

        impl ShownNotifications {
            /// Wait until notification `id` is shown; its actions.
            fn actions(&self, id: u32) -> Vec<String> {
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    let shown = self.0.lock().expect("shown notifications").get(&id).cloned();
                    if let Some((_, actions)) = shown {
                        return actions;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "notification {id} was never shown"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }

            fn run_key(&self, id: u32) -> String {
                let actions = self.actions(id);
                let run = actions.iter().find(|key| key.starts_with(RUN));
                run.cloned().expect("a Run task action")
            }
        }

        /// A notification server that says it is GNOME Shell, on a private
        /// bus. Like a real server, a `Notify` with the id of a shown
        /// notification replaces it, buttons included.
        struct StubServer {
            shown: ShownNotifications,
            last_id: Arc<AtomicU32>,
        }

        #[zbus::interface(name = "org.freedesktop.Notifications")]
        impl StubServer {
            fn get_capabilities(&self) -> Vec<String> {
                vec!["actions".to_owned(), "body".to_owned()]
            }

            #[zbus(out_args("name", "vendor", "version", "spec_version"))]
            fn get_server_information(&self) -> (String, String, String, String) {
                let info = ("gnome-shell", "GNOME", "46.0", "1.2");
                (info.0.into(), info.1.into(), info.2.into(), info.3.into())
            }

            #[allow(clippy::too_many_arguments)]
            fn notify(
                &self,
                _app_name: String,
                replaces_id: u32,
                _app_icon: String,
                _summary: String,
                _body: String,
                actions: Vec<String>,
                _hints: HashMap<String, OwnedValue>,
                _expire_timeout: i32,
                #[zbus(header)] header: zbus::message::Header<'_>,
            ) -> u32 {
                let sender = header.sender().map(ToString::to_string).unwrap_or_default();
                let mut shown = self.shown.0.lock().expect("shown notifications");
                let id = if replaces_id != 0 && shown.contains_key(&replaces_id) {
                    replaces_id
                } else {
                    self.last_id.fetch_add(1, Ordering::SeqCst) + 1
                };
                shown.insert(id, (sender, actions));
                id
            }

            fn close_notification(&self, id: u32) {
                self.shown.0.lock().expect("shown notifications").remove(&id);
            }
        }

        /// A private session bus, killed when dropped.
        struct PrivateBus {
            daemon: Child,
            address: String,
            _dir: tempfile::TempDir,
        }

        impl Drop for PrivateBus {
            fn drop(&mut self) {
                let _ = self.daemon.kill();
                let _ = self.daemon.wait();
            }
        }

        /// Start a private session bus. `dbus-daemon` must be on PATH, as
        /// for tests/linux_sni_tray.rs: without it the test fails, saying
        /// so, rather than passing without having run.
        fn private_bus() -> PrivateBus {
            let dir = tempfile::Builder::new()
                .prefix("ah-read-back-bus-")
                .tempdir_in("/tmp")
                .expect("bus directory");
            let socket = dir.path().join("bus");
            let config = dir.path().join("bus.conf");
            std::fs::write(
                &config,
                format!(
                    "<busconfig><type>session</type><listen>unix:path={}</listen>\
                     <auth>EXTERNAL</auth><policy context=\"default\">\
                     <allow send_destination=\"*\" eavesdrop=\"true\"/>\
                     <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
                    socket.display()
                ),
            )
            .expect("bus config");
            let daemon = Command::new("dbus-daemon")
                .args(["--nofork", "--config-file"])
                .arg(&config)
                .stderr(std::fs::File::create(dir.path().join("dbus.log")).expect("dbus log"))
                .spawn()
                .expect(
                    "start dbus-daemon: this test needs it on PATH (it is not skipped without \
                     it, so that a run without it is never counted as a pass)",
                );
            let deadline = Instant::now() + Duration::from_secs(20);
            while !socket.exists() {
                assert!(Instant::now() < deadline, "the private bus never started");
                std::thread::sleep(Duration::from_millis(10));
            }
            let address = format!("unix:path={}", socket.display());
            PrivateBus {
                daemon,
                address,
                _dir: dir,
            }
        }

        fn connect(bus: &PrivateBus) -> Connection {
            Builder::address(bus.address.as_str())
                .expect("bus address")
                .build()
                .expect("connect to the private bus")
        }

        /// What the read-back's handler delivered within `wait`, if anything.
        fn delivered(answers: &mpsc::Receiver<ReadBackAnswer>, wait: Duration) -> Option<String> {
            answers.recv_timeout(wait).ok().map(|answer| match answer {
                ReadBackAnswer::Run(proof) => format!("run:{:?}", proof.origin()),
                ReadBackAnswer::NotAttested(why) => format!("not-attested:{why}"),
                ReadBackAnswer::Edit => "edit".to_owned(),
                ReadBackAnswer::Cancel => "cancel".to_owned(),
            })
        }

        /// On a real (private) session bus with a stub GNOME Shell server, on
        /// a test allowlist that holds it and with no arming delay: the
        /// notification carries "Cancel", "Edit" and "Run task" in that
        /// order, keyed with this read-back's nonce and no `default` action;
        /// an `ActionInvoked` forged by another peer with our exact "Run
        /// task" key, and a click on a notification that replaced ours by id
        /// (its own "Run task", and its body), deliver nothing; the server's
        /// own "Run task" delivers a relayed run, attested from the sender's
        /// process (this test's own, as the stub serves from it), without
        /// ending the read-back; and the server's `NotificationClosed`
        /// cancels it.
        /// Falsifying mutations: drop all three sender checks (the match
        /// rule's `sender`, the listener's `sender != listener_owner`
        /// `continue`, and the one in `verified_action`) — the forged signal
        /// then delivers a run; dropping only one or two of them does not
        /// falsify this test, as the others still refuse it. Drop the nonce
        /// check in `verified_action` (the replacing notification's "Run
        /// task" then delivers a run). Map `NotificationClosed` to nothing
        /// (no cancel arrives). Reorder `read_back_actions` or add a
        /// `default` key (the order assertion fails).
        #[test]
        fn forged_replaced_and_closed_answers_on_a_private_bus() {
            let mut log = TestLog::new("forged_replaced_and_closed_answers_on_a_private_bus");
            let bus = private_bus();
            let shown = ShownNotifications::default();
            let server = Builder::address(bus.address.as_str())
                .expect("bus address")
                .name(SERVER)
                .expect("server name")
                .serve_at(
                    PATH,
                    StubServer {
                        shown: shown.clone(),
                        last_id: Arc::new(AtomicU32::new(0)),
                    },
                )
                .expect("serve the stub server")
                .build()
                .expect("start the stub server");
            let forger = connect(&bus);
            let replacer = connect(&bus);
            let pending = Arc::new(PendingReadBacks::new(Arc::new(|| Some(Duration::ZERO))));
            let answers = pending.expect_answer(NONCE);
            let route = AnswerRoute::for_test(Arc::clone(&pending), no_automation());
            let read_back = ReadBack {
                nonce: NONCE.to_owned(),
                title: "Run this task? Agent Harbor heard:".to_owned(),
                body: "run the tests".to_owned(),
                ttl: Duration::from_secs(30),
            };
            let presentation = show_on(
                connect(&bus),
                &read_back,
                route,
                GNOME_FOR_TEST,
                None,
                Duration::ZERO,
            )
            .expect("show the read-back");
            assert!(matches!(presentation, Presentation::Shown { .. }));

            let actions = shown.actions(1);
            let our_run_key = shown.run_key(1);
            forger
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVER,
                    "ActionInvoked",
                    &(1_u32, &our_run_key),
                )
                .expect("forge ActionInvoked");
            let after_forgery = delivered(&answers, Duration::from_millis(500));

            let replacing_actions = ["agent-harbor-run-task:forged", "Run task"];
            replacer
                .call_method(
                    Some(SERVER),
                    PATH,
                    Some(SERVER),
                    "Notify",
                    &(
                        "Other",
                        1_u32,
                        "",
                        "Looks harmless",
                        "Click Run task",
                        &replacing_actions[..],
                        HashMap::<&str, Value<'_>>::new(),
                        0_i32,
                    ),
                )
                .expect("replace our notification");
            let replaced_run_key = shown.run_key(1);
            for key in [replaced_run_key.as_str(), "default"] {
                server
                    .emit_signal(None::<&str>, PATH, SERVER, "ActionInvoked", &(1_u32, key))
                    .expect("emit ActionInvoked");
            }
            let after_replacement = delivered(&answers, Duration::from_millis(500));

            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVER,
                    "ActionInvoked",
                    &(1_u32, &our_run_key),
                )
                .expect("emit ActionInvoked");
            let servers_run = delivered(&answers, Duration::from_secs(30));
            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVER,
                    "NotificationClosed",
                    &(1_u32, 2_u32),
                )
                .expect("emit NotificationClosed");
            let after_close = delivered(&answers, Duration::from_secs(30));
            log.write(format!(
                "actions={actions:?} after_forgery={after_forgery:?} \
                 replaced_run_key={replaced_run_key} after_replacement={after_replacement:?} \
                 servers_run={servers_run:?} after_close={after_close:?}"
            ));

            assert_eq!(actions, read_back_actions(NONCE));
            assert_eq!(
                actions.iter().skip(1).step_by(2).map(String::as_str).collect::<Vec<_>>(),
                ["Cancel", "Edit", "Run task"]
            );
            assert!(!actions.iter().any(|key| key == "default"));
            assert_eq!(after_forgery, None);
            assert_eq!(replaced_run_key, "agent-harbor-run-task:forged");
            assert_eq!(after_replacement, None);
            let servers_run = servers_run.expect("the server's own Run task is delivered");
            assert!(servers_run.starts_with("run:"), "{servers_run}");
            // A person's only when /proc shows this process unsandboxed; the
            // pid is then this process's.
            if servers_run.contains("Person") {
                assert!(
                    servers_run.contains(&format!("pid: {}", std::process::id())),
                    "{servers_run}"
                );
            }
            assert_eq!(after_close.as_deref(), Some("cancel"));
        }

        /// A stub GNOME Shell server serving on `bus`, and what it shows.
        fn serve_stub(bus: &PrivateBus) -> (Connection, ShownNotifications) {
            let shown = ShownNotifications::default();
            let server = Builder::address(bus.address.as_str())
                .expect("bus address")
                .name(SERVER)
                .expect("server name")
                .serve_at(
                    PATH,
                    StubServer {
                        shown: shown.clone(),
                        last_id: Arc::new(AtomicU32::new(0)),
                    },
                )
                .expect("serve the stub server")
                .build()
                .expect("start the stub server");
            (server, shown)
        }

        fn test_read_back() -> ReadBack {
            ReadBack {
                nonce: NONCE.to_owned(),
                title: "Run this task? Agent Harbor heard:".to_owned(),
                body: "run the tests".to_owned(),
                ttl: Duration::from_secs(30),
            }
        }

        /// With the shipped (empty) allowlist, a server that says it is
        /// GNOME Shell does not get the read-back: `show_on` reports it
        /// unverifiable (so the presenter falls back to the launcher's
        /// confirm view) and the server is sent no notification.
        /// Falsifying mutation: put `("gnome-shell", "GNOME")` on
        /// `ALLOWLISTED_SERVERS` (the read-back is then shown).
        #[test]
        fn the_shipped_allowlist_sends_gnome_no_read_back_on_a_private_bus() {
            let mut log =
                TestLog::new("the_shipped_allowlist_sends_gnome_no_read_back_on_a_private_bus");
            let bus = private_bus();
            let (_server, shown) = serve_stub(&bus);
            let pending = Arc::new(PendingReadBacks::new(Arc::new(|| Some(Duration::ZERO))));
            let route = AnswerRoute::for_test(Arc::clone(&pending), no_automation());
            let presentation = show_on(
                connect(&bus),
                &test_read_back(),
                route,
                ALLOWLISTED_SERVERS,
                None,
                NOTIFICATION_ARMING_DELAY,
            )
            .expect("ask the server");
            let unverifiable = match &presentation {
                Presentation::Unverifiable(why) => Some(*why),
                Presentation::Shown { .. } => None,
            };
            let notified = shown.0.lock().expect("shown notifications").len();
            log.write(format!("unverifiable={unverifiable:?} notified={notified}"));
            assert!(unverifiable.is_some_and(|why| why.contains("not one whose action path")));
            assert_eq!(notified, 0);
        }

        /// The server's own "Run task" that arrives sooner than the arming
        /// delay after the notification was shown is ignored; the read-back
        /// stays open, and the server's "Cancel" is still delivered.
        /// Falsifying mutation: drop the `Action::Run if shown_at.elapsed() <
        /// arming` arm in the listener (the early run is then delivered).
        #[test]
        fn a_run_sooner_than_the_arming_delay_is_ignored_on_a_private_bus() {
            let mut log =
                TestLog::new("a_run_sooner_than_the_arming_delay_is_ignored_on_a_private_bus");
            let bus = private_bus();
            let (server, shown) = serve_stub(&bus);
            let pending = Arc::new(PendingReadBacks::new(Arc::new(|| Some(Duration::ZERO))));
            let answers = pending.expect_answer(NONCE);
            let route = AnswerRoute::for_test(Arc::clone(&pending), no_automation());
            // Far longer than the test runs: every Run here is early.
            let arming = Duration::from_secs(3_600);
            let presentation = show_on(
                connect(&bus),
                &test_read_back(),
                route,
                GNOME_FOR_TEST,
                None,
                arming,
            )
            .expect("show the read-back");
            assert!(matches!(presentation, Presentation::Shown { .. }));
            let run_key = shown.run_key(1);
            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVER,
                    "ActionInvoked",
                    &(1_u32, &run_key),
                )
                .expect("emit ActionInvoked");
            let early_run = delivered(&answers, Duration::from_millis(500));
            let cancel_key = action_key(CANCEL, NONCE);
            server
                .emit_signal(
                    None::<&str>,
                    PATH,
                    SERVER,
                    "ActionInvoked",
                    &(1_u32, &cancel_key),
                )
                .expect("emit ActionInvoked");
            let cancel = delivered(&answers, Duration::from_secs(30));
            log.write(format!("early_run={early_run:?} cancel={cancel:?}"));
            assert_eq!(early_run, None);
            assert_eq!(cancel.as_deref(), Some("cancel"));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::voice_confirm::tests::TestLog;

    /// A notice body is shown as written by a server that interprets
    /// markup. Falsifying mutation: drop an arm of `escape_markup` (the
    /// `<b>` would render as bold and hide its tags, or `&amp;` as `&`).
    #[test]
    fn markup_in_a_notice_is_shown_as_written() {
        let mut log = TestLog::new("markup_in_a_notice_is_shown_as_written");
        let escaped = escape_markup("delete <b>all</b> & say &amp;");
        log.write(format!("escaped={escaped}"));
        assert_eq!(escaped, "delete &lt;b&gt;all&lt;/b&gt; &amp; say &amp;amp;");
    }
}
