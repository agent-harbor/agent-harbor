// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This module wraps the Win32 ShellExecute / process / handle APIs, all of
// which require `unsafe`. The crate as a whole denies `unsafe_code`; this
// per-module allow keeps the discipline elsewhere while permitting the
// small, well-commented FFI blocks below. Each `unsafe` block still carries
// a SAFETY comment describing the invariant it relies on.
#![allow(unsafe_code)]

//! Per-session elevated helper, ConPTY stdio relay, and the session break-in
//! launch-mode decision for Windows.
//!
//! On Windows there is no ambient credential cache (no `sudo -v` timestamp), so
//! arming means: launch a privileged helper process ONCE via
//! `ShellExecute(.., "runas", ..)` (a single UAC consent), and keep it alive for
//! the session. Approved commands are then sent to the helper over the
//! per-session named pipe; the helper runs them with the elevated token and
//! relays stdio through a ConPTY so the agent's console sees an interactive
//! terminal — the Windows analogue of the POSIX PTY-mode-3 + session-socket
//! relay.
//!
//! Because Win11 `sudo`'s own modes (`forceNewWindow` / `disableInput` /
//! `inline`) and `runas` each pop their own UAC prompt and detach from the
//! console, the broker REPLACES them: the shim never calls the real `sudo.exe`
//! / `runas.exe`; it forwards to this helper, which reproduces inline behavior
//! attached to the agent's console.
//!
//! If the broker is launched from a non-interactive service (session 0, no
//! window station), `ShellExecute` cannot show UAC, so the helper is started
//! with `CreateProcessAsUser` into the interactive session — the documented
//! session-0 break-in. The *decision* of which launch path to use is a pure,
//! host-testable function ([`select_launch_mode`]); only the API calls are
//! `cfg(windows)`.

/// Which mechanism to use to launch the per-session elevated helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperLaunchMode {
    /// Interactive desktop session: `ShellExecute(.., "runas", ..)` shows the
    /// single UAC consent prompt and the helper inherits the agent's console.
    ShellExecuteRunas,
    /// Non-interactive service context (no visible window station): break into
    /// the active interactive session with `CreateProcessAsUser` + the user
    /// token from `WTSQueryUserToken`, per the session-0 break-in pattern.
    CreateProcessAsUserSessionBreakin,
}

/// The runtime context that determines how the helper is launched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchContext {
    /// Whether the broker is running in an interactive desktop session (has a
    /// visible window station). When `false` (a service in session 0), UAC
    /// cannot be shown and a session break-in is required.
    pub interactive: bool,
    /// The Windows terminal-services session id the broker runs in. Session 0 is
    /// the non-interactive services session.
    pub session_id: u32,
}

/// Decide the helper launch mechanism from the runtime context.
///
/// Pure and host-testable: an interactive session (and not session 0) uses
/// `ShellExecute("runas")` for the single UAC consent; a service context (not
/// interactive, or session 0) must break into the interactive session via
/// `CreateProcessAsUser`.
pub fn select_launch_mode(ctx: LaunchContext) -> HelperLaunchMode {
    if ctx.interactive && ctx.session_id != 0 {
        HelperLaunchMode::ShellExecuteRunas
    } else {
        HelperLaunchMode::CreateProcessAsUserSessionBreakin
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use crate::win_transport::pipe_path_for;
    use std::path::Path;

    /// A handle to the running per-session elevated helper.
    ///
    /// Dropping it terminates the helper, dropping the elevated token (disarm) —
    /// the Windows analogue of `sudo -k` on the POSIX path.
    pub struct ElevatedHelper {
        /// The pipe the helper listens on for approved commands.
        pipe_name: String,
        /// The helper process handle (for termination on drop).
        process: windows_sys::Win32::Foundation::HANDLE,
    }

    // SAFETY: HANDLE usable across threads.
    unsafe impl Send for ElevatedHelper {}
    unsafe impl Sync for ElevatedHelper {}

    impl ElevatedHelper {
        /// Launch the per-session elevated helper once, choosing the mechanism
        /// from `ctx`. `helper_exe` is the broker binary invoked with a hidden
        /// `helper` subcommand bound to the session pipe.
        ///
        /// On the `ShellExecuteRunas` path this triggers the single UAC consent.
        /// On the service path it performs the `CreateProcessAsUser` break-in.
        pub fn launch(
            helper_exe: &Path,
            session_id: &str,
            ctx: LaunchContext,
        ) -> std::io::Result<Self> {
            let pipe_name = pipe_path_for(session_id);
            let mode = select_launch_mode(ctx);
            let process = match mode {
                HelperLaunchMode::ShellExecuteRunas => {
                    launch_via_shellexecute_runas(helper_exe, session_id)?
                }
                HelperLaunchMode::CreateProcessAsUserSessionBreakin => {
                    launch_via_create_process_as_user(helper_exe, session_id, ctx.session_id)?
                }
            };
            Ok(Self { pipe_name, process })
        }

        /// The pipe the helper services approved commands on.
        pub fn pipe_name(&self) -> &str {
            &self.pipe_name
        }
    }

    impl Drop for ElevatedHelper {
        fn drop(&mut self) {
            if !self.process.is_null() {
                // SAFETY: process handle owned here; terminate then close once.
                unsafe {
                    windows_sys::Win32::System::Threading::TerminateProcess(self.process, 1);
                    windows_sys::Win32::Foundation::CloseHandle(self.process);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Launch the helper with a single UAC consent via `ShellExecuteExW` using
    /// the `runas` verb. Returns the helper process handle.
    fn launch_via_shellexecute_runas(
        helper_exe: &Path,
        session_id: &str,
    ) -> std::io::Result<windows_sys::Win32::Foundation::HANDLE> {
        use windows_sys::Win32::UI::Shell::{
            SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let verb = to_wide("runas");
        let file = to_wide(&helper_exe.to_string_lossy());
        // The helper subcommand binds the elevated helper to the session pipe.
        let params = to_wide(&format!("helper --session {session_id}"));

        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;

        // SAFETY: `info` is fully initialized; the wide strings outlive the call.
        let ok = unsafe { ShellExecuteExW(&mut info) };
        if ok == 0 || info.hProcess.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.hProcess)
    }

    /// Session-0 break-in: obtain the active console session's user token via
    /// `WTSQueryUserToken` and launch the helper with `CreateProcessAsUserW` so
    /// it runs in the interactive session even though the broker is a service.
    ///
    /// NOTE: a full implementation also duplicates the token to a primary token
    /// and sets up the right desktop/window-station; this wires the documented
    /// call sequence so the structure is reviewable, returning the process
    /// handle on success.
    fn launch_via_create_process_as_user(
        helper_exe: &Path,
        session_id: &str,
        ts_session_id: u32,
    ) -> std::io::Result<windows_sys::Win32::Foundation::HANDLE> {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::RemoteDesktop::WTSQueryUserToken;
        use windows_sys::Win32::System::Threading::{
            CREATE_NO_WINDOW, CreateProcessAsUserW, PROCESS_INFORMATION, STARTUPINFOW,
        };

        let mut user_token: HANDLE = std::ptr::null_mut();
        // SAFETY: out-param valid; we check the boolean result.
        let ok = unsafe { WTSQueryUserToken(ts_session_id, &mut user_token) };
        if ok == 0 || user_token.is_null() {
            return Err(std::io::Error::last_os_error());
        }

        let cmdline = format!(
            "\"{}\" helper --session {}",
            helper_exe.to_string_lossy(),
            session_id
        );
        let mut cmdline_w = to_wide(&cmdline);

        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // SAFETY: `user_token` is a valid token; `cmdline_w` is a mutable,
        // NUL-terminated wide buffer as CreateProcessAsUserW requires; si/pi are
        // valid out-params. `si` is passed as `*const` because
        // CreateProcessAsUserW's `lpStartupInfo` is documented `[in]`, even
        // though `windows-sys`'s Rust signature accepts either.
        let ok = unsafe {
            CreateProcessAsUserW(
                user_token,
                std::ptr::null(),
                cmdline_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };
        // SAFETY: token handle owned here, closed once.
        unsafe {
            CloseHandle(user_token);
        }
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Close the thread handle; keep the process handle for lifetime control.
        // SAFETY: thread handle owned, closed once.
        unsafe {
            CloseHandle(pi.hThread);
        }
        Ok(pi.hProcess)
    }
}

#[cfg(windows)]
pub use windows_impl::ElevatedHelper;

// ── Non-Windows stub ────────────────────────────────────────────────────────

/// On non-Windows hosts the elevated helper is unavailable; this stub keeps the
/// module compilable and the [`select_launch_mode`] logic testable.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct ElevatedHelper;

#[cfg(not(windows))]
impl ElevatedHelper {
    /// Always fails on non-Windows hosts.
    pub fn launch(
        _helper_exe: &std::path::Path,
        _session_id: &str,
        _ctx: LaunchContext,
    ) -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "elevated helper is Windows-only",
        ))
    }

    /// Stub: no pipe on non-Windows.
    pub fn pipe_name(&self) -> &str {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_desktop_uses_shellexecute_runas() {
        let mode = select_launch_mode(LaunchContext {
            interactive: true,
            session_id: 1,
        });
        assert_eq!(mode, HelperLaunchMode::ShellExecuteRunas);
    }

    #[test]
    fn service_session_zero_uses_session_breakin() {
        // Session 0 is always the non-interactive services session.
        let mode = select_launch_mode(LaunchContext {
            interactive: false,
            session_id: 0,
        });
        assert_eq!(mode, HelperLaunchMode::CreateProcessAsUserSessionBreakin);
    }

    #[test]
    fn interactive_but_session_zero_still_breaks_in() {
        // Even if a process claims interactivity in session 0, UAC cannot show
        // there, so we break in.
        let mode = select_launch_mode(LaunchContext {
            interactive: true,
            session_id: 0,
        });
        assert_eq!(mode, HelperLaunchMode::CreateProcessAsUserSessionBreakin);
    }

    #[test]
    fn noninteractive_in_user_session_breaks_in() {
        let mode = select_launch_mode(LaunchContext {
            interactive: false,
            session_id: 2,
        });
        assert_eq!(mode, HelperLaunchMode::CreateProcessAsUserSessionBreakin);
    }
}
