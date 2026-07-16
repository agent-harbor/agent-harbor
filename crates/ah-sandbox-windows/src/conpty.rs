// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows Pseudo Console (ConPTY) support for interactive sandbox processes.
//!
//! Wraps the Windows ConPTY APIs (`CreatePseudoConsole`, `ResizePseudoConsole`,
//! `ClosePseudoConsole`) to provide terminal-like I/O for sandboxed processes.
//!
//! ConPTY creates a pseudo-console that translates between a VT-capable host
//! application and a console-mode child process, enabling interactive terminal
//! sessions inside the sandbox.
//!
//! # Usage
//!
//! 1. Create a `ConPtySession` with desired terminal dimensions.
//! 2. When launching a process, pass the `hpc` handle via
//!    `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` in `UpdateProcThreadAttribute`.
//! 3. Read from `output_handle()` for process output.
//! 4. Write to `input_handle()` for process input.
//! 5. The session is closed on drop.

#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Errors from ConPTY operations.
#[derive(Debug, thiserror::Error)]
pub enum ConPtyError {
    #[error("failed to create pseudo console: HRESULT 0x{0:08X}")]
    CreateFailed(u32),
    #[error("failed to resize pseudo console: HRESULT 0x{0:08X}")]
    ResizeFailed(u32),
    #[error("failed to create pipe: {0}")]
    PipeCreation(String),
    #[error("not available on this platform")]
    NotSupported,
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, S_OK};
    use windows_sys::Win32::System::Pipes::CreatePipe;

    // ConPTY APIs are not in windows-sys 0.60, so we declare them manually.
    // They are exported from kernel32.dll. The names are canonical Win32
    // typedefs (`HPCON`, `COORD` — see `wincon.h` / `consoleapi3.h`); keeping
    // them uppercase makes cross-referencing MSDN and matching the ABI
    // trivial, so we opt this module's Win32 typedefs out of the
    // upper-case-acronyms lint.

    /// Opaque handle to a pseudo console.
    #[allow(clippy::upper_case_acronyms)]
    type HPCON = *mut c_void;

    /// COORD structure for console dimensions.
    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(clippy::upper_case_acronyms)]
    struct COORD {
        x: i16,
        y: i16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePseudoConsole(
            size: COORD,
            h_input: HANDLE,
            h_output: HANDLE,
            dw_flags: u32,
            ph_pc: *mut HPCON,
        ) -> i32;

        fn ResizePseudoConsole(h_pc: HPCON, size: COORD) -> i32;

        fn ClosePseudoConsole(h_pc: HPCON);
    }

    /// RAII wrapper for a Windows HANDLE.
    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    // SAFETY: HANDLE values can be used across threads.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    /// A Windows Pseudo Console (ConPTY) session.
    ///
    /// Provides terminal-like I/O pipes for communicating with a console
    /// process. The parent reads from `output_handle()` and writes to
    /// `input_handle()`.
    pub struct ConPtySession {
        hpc: HPCON,
        /// Pipe the parent writes to (becomes the PTY's stdin).
        pty_input: OwnedHandle,
        /// Pipe the parent reads from (becomes the PTY's stdout).
        pty_output: OwnedHandle,
        // We hold onto the child-side pipe handles so they stay open.
        // They are closed on drop, after the pseudo console is closed.
        _child_input: OwnedHandle,
        _child_output: OwnedHandle,
    }

    // SAFETY: The ConPTY handle and pipe handles can be used across threads.
    unsafe impl Send for ConPtySession {}
    unsafe impl Sync for ConPtySession {}

    impl ConPtySession {
        /// Create a new pseudo console with the given terminal dimensions.
        ///
        /// # Arguments
        /// * `cols` - Number of columns (width).
        /// * `rows` - Number of rows (height).
        pub fn create(cols: i16, rows: i16) -> Result<Self, ConPtyError> {
            // Create two pipe pairs:
            // Pair 1: parent_write -> child_read (PTY input)
            // Pair 2: child_write -> parent_read (PTY output)

            let mut pty_input_read: HANDLE = std::ptr::null_mut();
            let mut pty_input_write: HANDLE = std::ptr::null_mut();
            let mut pty_output_read: HANDLE = std::ptr::null_mut();
            let mut pty_output_write: HANDLE = std::ptr::null_mut();

            let ok1 = unsafe {
                CreatePipe(
                    &mut pty_input_read,
                    &mut pty_input_write,
                    std::ptr::null(),
                    0,
                )
            };
            if ok1 == 0 {
                return Err(ConPtyError::PipeCreation(format!(
                    "CreatePipe (input) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let ok2 = unsafe {
                CreatePipe(
                    &mut pty_output_read,
                    &mut pty_output_write,
                    std::ptr::null(),
                    0,
                )
            };
            if ok2 == 0 {
                unsafe {
                    CloseHandle(pty_input_read);
                    CloseHandle(pty_input_write);
                }
                return Err(ConPtyError::PipeCreation(format!(
                    "CreatePipe (output) failed: {}",
                    std::io::Error::last_os_error()
                )));
            }

            let child_input = OwnedHandle(pty_input_read);
            let parent_write = OwnedHandle(pty_input_write);
            let parent_read = OwnedHandle(pty_output_read);
            let child_output = OwnedHandle(pty_output_write);

            let size = COORD { x: cols, y: rows };
            let mut hpc: HPCON = std::ptr::null_mut();

            let hr = unsafe {
                CreatePseudoConsole(size, child_input.raw(), child_output.raw(), 0, &mut hpc)
            };

            if hr != S_OK {
                return Err(ConPtyError::CreateFailed(hr as u32));
            }

            Ok(Self {
                hpc,
                pty_input: parent_write,
                pty_output: parent_read,
                _child_input: child_input,
                _child_output: child_output,
            })
        }

        /// Resize the pseudo console.
        pub fn resize(&self, cols: i16, rows: i16) -> Result<(), ConPtyError> {
            let size = COORD { x: cols, y: rows };
            let hr = unsafe { ResizePseudoConsole(self.hpc, size) };
            if hr != S_OK {
                return Err(ConPtyError::ResizeFailed(hr as u32));
            }
            Ok(())
        }

        /// Get the handle the parent should write to (sends input to the PTY).
        pub fn input_handle(&self) -> HANDLE {
            self.pty_input.raw()
        }

        /// Get the handle the parent should read from (receives output from the PTY).
        pub fn output_handle(&self) -> HANDLE {
            self.pty_output.raw()
        }

        /// Get the raw HPCON handle for use with `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`.
        pub fn hpc_handle(&self) -> *mut c_void {
            self.hpc
        }
    }

    impl Drop for ConPtySession {
        fn drop(&mut self) {
            if !self.hpc.is_null() {
                unsafe {
                    ClosePseudoConsole(self.hpc);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::*;

// ── Non-Windows stubs ───────────────────────────────────────────────────────

#[cfg(not(windows))]
pub struct ConPtySession;

#[cfg(not(windows))]
impl ConPtySession {
    pub fn create(_cols: i16, _rows: i16) -> Result<Self, ConPtyError> {
        Err(ConPtyError::NotSupported)
    }

    pub fn resize(&self, _cols: i16, _rows: i16) -> Result<(), ConPtyError> {
        Err(ConPtyError::NotSupported)
    }
}
