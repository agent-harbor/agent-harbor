// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Another process asks the running Background Process to quit.
//!
//! The Windows updater (`specs/Packaging.md` § "Windows Updates", BPP-M2u)
//! closes what it owns before `msiexec` replaces the installation, and it must
//! close the Background Process through its own quit path, never with
//! `TerminateProcess` (§ "Packaged Component Upgrade Stance": the Background
//! Process is never force-quit by a package upgrade). On macOS and Linux the
//! login supervisor's SIGTERM serves that purpose; Windows has no signal a GUI
//! process without a console can receive, so the running instance listens on
//! a named event instead:
//!
//! - the running instance creates the auto-reset event [`QUIT_EVENT_NAME`] in
//!   its logon session's `Local\` namespace and a thread waits on it; when it
//!   is set, the thread hands [`crate::tray::TrayAction::Quit`] to the tray's
//!   action dispatcher, so the quit runs exactly as the tray's Quit item does;
//! - `ah-background quit` opens that event and sets it. It exits 0 when it
//!   signalled an instance and 3 when no instance runs in this session.
//!
//! The event lives only while the instance holds its handle, so no stale
//! request survives the instance, and a `quit` run while none runs finds no
//! event. `Local\` keeps the request inside the caller's logon session: the
//! GUI asks its own session's Background Process, never another user's.
//! See <https://learn.microsoft.com/windows/win32/sync/using-event-objects>
//! and <https://learn.microsoft.com/windows/win32/termserv/kernel-object-namespaces>.

/// The named event the running instance waits on (Windows only).
pub const QUIT_EVENT_NAME: &str = "Local\\AgentHarbor.Background.Quit";

/// The exit status of `ah-background quit` when no instance runs.
pub const NO_INSTANCE_EXIT_CODE: i32 = 3;

/// What `ah-background quit` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitRequestOutcome {
    /// A running instance was asked to quit; it quits through the tray's
    /// Quit path. The request does not wait for it to exit.
    Signalled,
    /// No instance runs in this logon session, so there was nothing to ask.
    NoInstance,
}

impl QuitRequestOutcome {
    /// The process exit status `ah-background quit` reports for this outcome.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Signalled => 0,
            Self::NoInstance => NO_INSTANCE_EXIT_CODE,
        }
    }

    /// The line `ah-background quit` prints on stderr.
    pub fn message(self) -> &'static str {
        match self {
            Self::Signalled => "ah-background quit: asked the running instance to quit",
            Self::NoInstance => "ah-background quit: no ah-background instance is running",
        }
    }
}

/// Run `wait` on a new thread and call `on_quit` once it returns `Ok`.
///
/// `wait` blocks until a quit is requested. When it fails (the wait itself
/// errored) `on_error` gets the error and nothing quits: a broken listener
/// must never end the instance. Separate from the Windows event so the
/// hand-off is testable on every platform.
// Only the Windows listener calls it outside tests.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn spawn_quit_listener<W, Q, E>(
    wait: W,
    on_quit: Q,
    on_error: E,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    W: FnOnce() -> std::io::Result<()> + Send + 'static,
    Q: FnOnce() + Send + 'static,
    E: FnOnce(std::io::Error) + Send + 'static,
{
    std::thread::Builder::new()
        .name("ah-background-quit-request".to_owned())
        .spawn(move || match wait() {
            Ok(()) => on_quit(),
            Err(err) => on_error(err),
        })
}

/// Ask the running instance to quit (`ah-background quit`).
#[cfg(windows)]
pub fn request_quit() -> anyhow::Result<QuitRequestOutcome> {
    windows_event::signal(QUIT_EVENT_NAME)
}

/// Ask the running instance to quit (`ah-background quit`). Only Windows has
/// this request; elsewhere the login supervisor stops the instance (SIGTERM).
#[cfg(not(windows))]
pub fn request_quit() -> anyhow::Result<QuitRequestOutcome> {
    Err(anyhow::anyhow!(
        "ah-background quit is only available on Windows; stop the instance through its \
         login supervisor or the tray's Quit item"
    ))
}

/// Create [`QUIT_EVENT_NAME`] and start the thread that waits on it; when the
/// event is set, `on_quit` runs once. The handle stays open for the life of
/// the process, which is what keeps the event (and so the request) available.
#[cfg(windows)]
pub(crate) fn listen_for_quit_requests<Q, E>(on_quit: Q, on_error: E) -> anyhow::Result<()>
where
    Q: FnOnce() + Send + 'static,
    E: FnOnce(std::io::Error) + Send + 'static,
{
    let event = windows_event::OwnedEvent::create(QUIT_EVENT_NAME)?;
    spawn_quit_listener(move || event.wait(), on_quit, on_error)
        .map_err(|err| anyhow::anyhow!("starting the quit-request thread: {err}"))?;
    Ok(())
}

/// The Win32 event calls. Declared here rather than through `windows-sys`:
/// they are five stable `kernel32` exports, and declaring them keeps this
/// crate's dependency set (and the workspace lock file) unchanged.
/// Signatures: <https://learn.microsoft.com/windows/win32/api/synchapi/>.
#[cfg(windows)]
mod windows_event {
    use super::QuitRequestOutcome;
    use anyhow::anyhow;
    use std::ffi::c_void;

    type Handle = *mut c_void;

    const FALSE: i32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;
    /// `EVENT_MODIFY_STATE`: the only right `SetEvent` needs.
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    /// What `OpenEventW` fails with when no event of that name exists.
    const ERROR_FILE_NOT_FOUND: i32 = 2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        fn OpenEventW(desired_access: u32, inherit: i32, name: *const u16) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// An event handle this process owns; closed on drop.
    pub(super) struct OwnedEvent(Handle);

    // SAFETY: a Win32 event handle may be used and closed from any thread.
    unsafe impl Send for OwnedEvent {}

    impl OwnedEvent {
        /// Create the auto-reset, initially unset event `name`. An event of
        /// that name may already exist only while another holder keeps it
        /// open; the instance lock means that is not another instance, and
        /// opening the existing one still lets `quit` reach this instance.
        pub(super) fn create(name: &str) -> anyhow::Result<Self> {
            let name_w = wide(name);
            // SAFETY: `name_w` is NUL-terminated and outlives the call; null
            // attributes request the default security descriptor (the
            // creator's token: this user, SYSTEM and Administrators).
            let handle = unsafe { CreateEventW(std::ptr::null(), FALSE, FALSE, name_w.as_ptr()) };
            if handle.is_null() {
                return Err(anyhow!(
                    "creating the quit-request event {name}: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self(handle))
        }

        /// Block until the event is set.
        pub(super) fn wait(&self) -> std::io::Result<()> {
            // SAFETY: `self.0` is a valid event handle for the life of `self`.
            match unsafe { WaitForSingleObject(self.0, INFINITE) } {
                WAIT_OBJECT_0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        }
    }

    impl Drop for OwnedEvent {
        fn drop(&mut self) {
            // SAFETY: the handle is owned and closed exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Open the event `name` and set it.
    pub(super) fn signal(name: &str) -> anyhow::Result<QuitRequestOutcome> {
        let name_w = wide(name);
        // SAFETY: `name_w` is NUL-terminated and outlives the call.
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, FALSE, name_w.as_ptr()) };
        if handle.is_null() {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) {
                return Ok(QuitRequestOutcome::NoInstance);
            }
            return Err(anyhow!("opening the quit-request event {name}: {err}"));
        }
        let event = OwnedEvent(handle);
        // SAFETY: `event.0` is a valid handle opened with EVENT_MODIFY_STATE.
        if unsafe { SetEvent(event.0) } == 0 {
            return Err(anyhow!(
                "setting the quit-request event {name}: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(QuitRequestOutcome::Signalled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn outcomes_map_to_the_documented_exit_codes() {
        assert_eq!(QuitRequestOutcome::Signalled.exit_code(), 0);
        assert_eq!(QuitRequestOutcome::NoInstance.exit_code(), 3);
    }

    #[test]
    fn the_event_lives_in_the_session_namespace() {
        // `Local\` keeps the request inside this logon session.
        assert!(QUIT_EVENT_NAME.starts_with("Local\\"));
    }

    #[test]
    fn a_completed_wait_runs_the_quit_once() {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (quit_tx, quit_rx) = mpsc::channel::<&'static str>();
        let handle = spawn_quit_listener(
            move || {
                release_rx.recv().map_err(std::io::Error::other)?;
                Ok(())
            },
            move || quit_tx.send("quit").expect("send"),
            |err| panic!("unexpected listener error: {err}"),
        )
        .expect("spawn");
        // Nothing happens before the request arrives.
        assert!(quit_rx.recv_timeout(Duration::from_millis(50)).is_err());
        release_tx.send(()).expect("release");
        assert_eq!(quit_rx.recv_timeout(Duration::from_secs(5)), Ok("quit"));
        handle.join().expect("join");
    }

    #[test]
    fn a_failed_wait_reports_and_never_quits() {
        let (error_tx, error_rx) = mpsc::channel::<String>();
        let handle = spawn_quit_listener(
            || Err(std::io::Error::other("wait failed")),
            || panic!("a failed wait must not quit the instance"),
            move |err| error_tx.send(err.to_string()).expect("send"),
        )
        .expect("spawn");
        assert_eq!(
            error_rx.recv_timeout(Duration::from_secs(5)).as_deref(),
            Ok("wait failed")
        );
        handle.join().expect("join");
    }

    #[cfg(not(windows))]
    #[test]
    fn quit_is_refused_off_windows() {
        let err = request_quit().expect_err("only Windows has the request");
        assert!(err.to_string().contains("only available on Windows"));
    }
}
