// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one prompt through which `ah` reads a secret from its standard input.
//!
//! Every `ah` prompt for a passphrase, password, key, token or other secret
//! goes through [`prompt_secret`] or [`read_secret`]
//! (`specs/Credential-Automation.md`, CRED-AREQ11 and § The Vault Passphrase on
//! a Device → Secret prompts; `specs/CLI/credentials.md` § Secret prompts):
//!
//! - **stdin is a terminal:** the prompt goes to stderr, the terminal's echo is
//!   off while the answer is typed, and the terminal's previous settings are
//!   restored when the read ends: by Enter, by end-of-input (Ctrl-D), by an
//!   error, or by Ctrl-C. The answer is never written anywhere; a newline goes
//!   to stderr after it, since the Enter the operator typed was not echoed.
//! - **stdin is not a terminal:** one line is read and its line terminator
//!   (`\n` or `\r\n`) removed, with nothing else trimmed, so piped and
//!   scripted input keeps working. Nothing about any terminal is changed.
//!
//! An empty answer is returned as such: the caller decides what an empty
//! answer means (for the vault passphrase, "no vault passphrase provided").
//!
//! [`read_secret_to_end`] is the same prompt for a secret that is a document
//! rather than a line (a provider's credential JSON pasted at
//! `ah credentials mint --from-stdin`): on a terminal it reads, without echo,
//! every line up to end-of-input ([`END_OF_INPUT_KEY`]); from a pipe, the
//! whole input.
//!
//! # Ctrl-C
//!
//! A destructor alone cannot restore the echo after Ctrl-C: the terminal sends
//! `SIGINT`, whose default action ends the process without unwinding. On Unix
//! the prompt therefore catches `SIGINT`, `SIGTERM`, `SIGHUP` and `SIGQUIT`
//! for the duration of the read (each one the process does not ignore). The
//! handler only records the signal and wakes the reader through a pipe, both
//! async-signal-safe (<https://man7.org/linux/man-pages/man7/signal-safety.7.html>);
//! the reader then restores the terminal and the previous signal dispositions
//! and delivers the signal again, so the process does what it would have done
//! on that signal without the prompt (by default it ends, as by Ctrl-C), only
//! with its terminal intact. This is how OpenSSH's `readpassphrase(3)` treats
//! the signals that arrive during a read
//! (<https://github.com/openssh/openssh-portable/blob/master/openbsd-compat/readpassphrase.c>).
//! A handler waking the reader through a pipe, and not by interrupting its
//! system call, is what makes this independent of which thread the kernel
//! delivers the signal to.
//!
//! On Windows the prompt clears `ENABLE_ECHO_INPUT` of the console's input
//! mode (<https://learn.microsoft.com/en-us/windows/console/setconsolemode>)
//! and registers a console control handler
//! (<https://learn.microsoft.com/en-us/windows/console/setconsolectrlhandler>)
//! that restores the mode on Ctrl-C or Ctrl-Break and then lets the next
//! handler (by default, the one that ends the process) run. Unlike a Unix
//! signal, the Ctrl-C cannot be held back until the read has ended: if a
//! handler registered earlier keeps the process alive (tokio's, while a
//! `tokio::signal::ctrl_c` listener is waiting), the standard library resumes
//! the interrupted console read, and what is typed after the Ctrl-C is shown.
//! A terminal that
//! is not a console (a mintty pseudo-terminal under MSYS2, which the standard
//! library also reports as a terminal) has no console mode to change; there
//! the answer is read as typed, and the terminal emulator's own echo applies.
//!
//! What no prompt can cover: `SIGKILL`, and a job-control stop (Ctrl-Z) while
//! the prompt waits, after which the shell may resume the process with its
//! own terminal settings.

use std::io::{self, BufRead, IsTerminal as _, Write};
use std::sync::{Mutex, PoisonError};

use zeroize::{Zeroize as _, Zeroizing};

/// A secret read from the operator, wiped from memory when dropped.
pub type Secret = Zeroizing<String>;

/// Whether the prompt text is written when stdin is not a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipedPrompt {
    /// Write the prompt to stderr in both cases: an interactive question that
    /// a script happens to answer through a pipe.
    Show,
    /// Write the prompt only on a terminal: a `--…-stdin` flag, where the
    /// piped secret is the documented input and a prompt would be noise.
    Hide,
}

/// What the prompt reads as the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Extent {
    /// One line, its line terminator removed.
    Line,
    /// Everything up to end-of-input, as it was typed or piped.
    ToEnd,
}

/// The key that ends the input on this platform's terminal, for the text of
/// a [`read_secret_to_end`] prompt.
#[cfg(not(windows))]
pub const END_OF_INPUT_KEY: &str = "Ctrl-D";
/// The key that ends the input on this platform's terminal, for the text of
/// a [`read_secret_to_end`] prompt.
#[cfg(windows)]
pub const END_OF_INPUT_KEY: &str = "Ctrl-Z, then Enter";

/// Serializes the prompts of one process: the terminal and the signal
/// dispositions it changes are process-wide.
static PROMPT_LOCK: Mutex<()> = Mutex::new(());

/// Ask for a secret with `prompt` (written to stderr as is, so it carries its
/// own trailing `": "`), and read the answer from stdin without echo when
/// stdin is a terminal. See the crate documentation for every exit path.
///
/// # Errors
///
/// A failed read or terminal operation; an answer that is not UTF-8
/// ([`io::ErrorKind::InvalidData`]); [`io::ErrorKind::Interrupted`] when a
/// signal interrupted the prompt and the process survived its delivery.
pub fn prompt_secret(prompt: &str) -> io::Result<Secret> {
    read_secret(prompt, PipedPrompt::Show)
}

/// [`prompt_secret`], with the choice of whether a piped stdin sees the
/// prompt too.
///
/// # Errors
///
/// As [`prompt_secret`].
pub fn read_secret(prompt: &str, piped: PipedPrompt) -> io::Result<Secret> {
    read_stdin(prompt, piped, Extent::Line)
}

/// A secret that is a document, not a line: on a terminal, everything typed
/// or pasted after `prompt` up to end-of-input ([`END_OF_INPUT_KEY`] at the
/// start of a line), without echo and with the terminal restored as by
/// [`prompt_secret`]; from a stdin that is not a terminal, the whole input.
/// Nothing is removed from the answer: the caller parses it.
///
/// # Errors
///
/// As [`prompt_secret`].
pub fn read_secret_to_end(prompt: &str, piped: PipedPrompt) -> io::Result<Secret> {
    read_stdin(prompt, piped, Extent::ToEnd)
}

/// The prompt on stdin: on a terminal without echo, else from the pipe.
fn read_stdin(prompt: &str, piped: PipedPrompt, extent: Extent) -> io::Result<Secret> {
    let _serial = PROMPT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let stdin = io::stdin();
    let mut stderr = io::stderr();
    if stdin.is_terminal() {
        return terminal::prompt(&stdin, prompt, &mut stderr, extent);
    }
    if piped == PipedPrompt::Show {
        stderr.write_all(prompt.as_bytes())?;
        stderr.flush()?;
    }
    read_from(&mut stdin.lock(), extent)
}

/// Read the answer from a reader that is not a terminal.
fn read_from(input: &mut impl BufRead, extent: Extent) -> io::Result<Secret> {
    match extent {
        Extent::Line => read_line_from(input),
        Extent::ToEnd => {
            let mut raw = Zeroizing::new(Vec::new());
            input.read_to_end(&mut raw)?;
            into_secret(raw, Extent::ToEnd)
        }
    }
}

/// Read one line from `input` and remove its line terminator (`\n` or
/// `\r\n`) and nothing else: the reading of a secret from a stdin that is not
/// a terminal. End of input before any byte yields an empty secret.
///
/// # Errors
///
/// A failed read, or a line that is not UTF-8 ([`io::ErrorKind::InvalidData`]).
pub fn read_line_from(input: &mut impl BufRead) -> io::Result<Secret> {
    let mut raw = Zeroizing::new(Vec::new());
    input.read_until(b'\n', &mut raw)?;
    into_secret(raw, Extent::Line)
}

/// Remove one trailing `\n`, and then one `\r` before it, from `line`.
pub fn strip_line_terminator(line: &mut Vec<u8>) {
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
}

/// The answer in `raw` as a [`Secret`]: for [`Extent::Line`], a line whose
/// terminator, if any, is removed; for [`Extent::ToEnd`], taken as it is.
fn into_secret(mut raw: Zeroizing<Vec<u8>>, extent: Extent) -> io::Result<Secret> {
    if extent == Extent::Line {
        strip_line_terminator(&mut raw);
    }
    match String::from_utf8(std::mem::take(&mut *raw)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(error) => {
            error.into_bytes().zeroize();
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the answer is not valid UTF-8",
            ))
        }
    }
}

#[cfg(unix)]
mod terminal {
    //! The prompt on a Unix terminal: echo off, signals caught for the
    //! duration of the read (crate documentation, § Ctrl-C).

    use std::io::{self, Write};
    use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd, RawFd};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicI32, Ordering};

    use libc::c_int;
    use zeroize::Zeroizing;

    use super::{Extent, Secret, into_secret};

    /// The signals caught while the prompt waits: the ones a terminal or a
    /// supervisor sends to end a process, after which the echo must be back.
    const CAUGHT_SIGNALS: [c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

    /// The first caught signal of the current prompt, `0` for none.
    static CAUGHT: AtomicI32 = AtomicI32::new(0);

    /// The write end of the wake-up pipe, `-1` until it exists. The pipe is
    /// created once and never closed, so a handler that runs late on another
    /// thread can never write into a descriptor number reused for something
    /// else.
    static WAKE_WRITE: AtomicI32 = AtomicI32::new(-1);

    /// The read end of the wake-up pipe (the reader's side).
    static WAKE_READ: OnceLock<RawFd> = OnceLock::new();

    /// How a prompt on the terminal ended.
    #[derive(Debug)]
    pub(crate) enum Outcome {
        /// The operator answered (possibly with an empty line or end-of-input).
        Answer(Secret),
        /// A signal arrived while the prompt waited; the terminal is restored.
        Interrupted(c_int),
    }

    /// The prompt on the terminal that is stdin. A signal that interrupted it
    /// is delivered again once the terminal is restored.
    pub(crate) fn prompt(
        stdin: &io::Stdin,
        prompt: &str,
        out: &mut dyn Write,
        extent: Extent,
    ) -> io::Result<Secret> {
        match prompt_on(stdin.as_fd(), prompt, out, extent)? {
            Outcome::Answer(secret) => Ok(secret),
            Outcome::Interrupted(signal) => {
                // The disposition the process had before the prompt is back:
                // the signal now does what it would have done without it
                // (by default, end the process). Only if it survives that does
                // the caller see the interruption as an error.
                // SAFETY: raise(3) with a valid signal number.
                unsafe { libc::raise(signal) };
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "the prompt was interrupted",
                ))
            }
        }
    }

    /// The prompt on the terminal `tty`: echo off, `prompt` to `out`, the
    /// answer read (one line, or up to end-of-input), the terminal and the
    /// signal dispositions restored, a newline to `out`. A signal is reported,
    /// not delivered (see [`prompt`]).
    pub(crate) fn prompt_on(
        tty: BorrowedFd<'_>,
        prompt: &str,
        out: &mut dyn Write,
        extent: Extent,
    ) -> io::Result<Outcome> {
        let quiet = QuietTerminal::start(tty.as_raw_fd())?;
        let read = out
            .write_all(prompt.as_bytes())
            .and_then(|()| out.flush())
            .and_then(|()| quiet.read_answer(extent));
        let caught = quiet.finish();
        // The Enter (or the Ctrl-C) was not echoed: end the prompt's line.
        let _ = out.write_all(b"\n").and_then(|()| out.flush());
        if let Some(signal) = caught {
            return Ok(Outcome::Interrupted(signal));
        }
        into_secret(read?, extent).map(Outcome::Answer)
    }

    /// The handler of [`CAUGHT_SIGNALS`] while a prompt waits: record the
    /// signal and wake the reader. Only async-signal-safe calls, and `errno`
    /// is preserved for the code the signal interrupted.
    extern "C" fn on_signal(signal: c_int) {
        let errno = saved_errno();
        let _ = CAUGHT.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
        let fd = WAKE_WRITE.load(Ordering::SeqCst);
        if fd >= 0 {
            let byte = 1u8;
            // SAFETY: write(2) of one byte from a live stack variable to the
            // non-blocking wake-up pipe; a full pipe already wakes the reader.
            unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
        }
        restore_errno(errno);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn errno_location() -> *mut c_int {
        // SAFETY: returns the calling thread's errno slot.
        unsafe { libc::__errno_location() }
    }

    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    fn errno_location() -> *mut c_int {
        // SAFETY: returns the calling thread's errno slot.
        unsafe { libc::__error() }
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd"
    ))]
    fn saved_errno() -> c_int {
        // SAFETY: the slot is valid for the life of the thread.
        unsafe { *errno_location() }
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd"
    ))]
    fn restore_errno(errno: c_int) {
        // SAFETY: the slot is valid for the life of the thread.
        unsafe { *errno_location() = errno };
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd"
    )))]
    fn saved_errno() -> c_int {
        0
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd"
    )))]
    fn restore_errno(_errno: c_int) {}

    /// The read end of the wake-up pipe, creating the pipe on first use. Both
    /// ends are close-on-exec and non-blocking.
    fn wake_pipe() -> io::Result<RawFd> {
        if let Some(fd) = WAKE_READ.get() {
            return Ok(*fd);
        }
        let mut fds = [-1 as c_int; 2];
        // SAFETY: pipe(2) fills the two-element array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in fds {
            set_flags(fd)?;
        }
        match WAKE_READ.set(fds[0]) {
            Ok(()) => {
                WAKE_WRITE.store(fds[1], Ordering::SeqCst);
                Ok(fds[0])
            }
            // Unreachable while prompts are serialized; keep the first pipe.
            Err(_) => {
                // SAFETY: both descriptors were created above and are unused.
                unsafe {
                    libc::close(fds[0]);
                    libc::close(fds[1]);
                }
                WAKE_READ.get().copied().ok_or_else(|| io::Error::other("no wake-up pipe"))
            }
        }
    }

    /// `FD_CLOEXEC` and `O_NONBLOCK` on `fd`.
    fn set_flags(fd: RawFd) -> io::Result<()> {
        // SAFETY: fcntl(2) on a descriptor this module owns.
        unsafe {
            let fd_flags = libc::fcntl(fd, libc::F_GETFD);
            if fd_flags < 0 || libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            let fl_flags = libc::fcntl(fd, libc::F_GETFL);
            if fl_flags < 0 || libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Empty the wake-up pipe of bytes a previous prompt's signals left.
    fn drain(fd: RawFd) {
        let mut buffer = [0u8; 64];
        // SAFETY: read(2) into a stack buffer from the non-blocking pipe.
        while unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
    }

    /// The terminal with its echo off and [`CAUGHT_SIGNALS`] caught, until
    /// [`QuietTerminal::finish`] or the destructor puts both back.
    struct QuietTerminal {
        tty: RawFd,
        wake: RawFd,
        /// The terminal's settings before the prompt.
        saved: libc::termios,
        /// The dispositions replaced, to put back in reverse order.
        previous: Vec<(c_int, libc::sigaction)>,
        restored: bool,
    }

    impl QuietTerminal {
        /// Catch the signals first and only then turn the echo off, so no
        /// signal can end the process between the two with the echo off.
        fn start(tty: RawFd) -> io::Result<Self> {
            let wake = wake_pipe()?;
            drain(wake);
            CAUGHT.store(0, Ordering::SeqCst);
            // SAFETY: tcgetattr(3) fills the zeroed termios.
            let saved = unsafe {
                let mut saved: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(tty, &mut saved) != 0 {
                    return Err(io::Error::last_os_error());
                }
                saved
            };
            let mut this = Self {
                tty,
                wake,
                saved,
                previous: Vec::with_capacity(CAUGHT_SIGNALS.len()),
                restored: false,
            };
            for signal in CAUGHT_SIGNALS {
                this.catch(signal)?;
            }
            let mut quiet = saved;
            // ECHONL would still echo the Enter; the prompt writes that
            // newline itself, to stderr.
            quiet.c_lflag &= !(libc::ECHO | libc::ECHONL);
            // SAFETY: tcsetattr(3) with settings derived from the terminal's.
            if unsafe { libc::tcsetattr(tty, libc::TCSANOW, &quiet) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(this)
        }

        /// Catch `signal` with [`on_signal`] unless the process ignores it
        /// (a `nohup` run must stay immune to the terminal's hang-up).
        fn catch(&mut self, signal: c_int) -> io::Result<()> {
            // SAFETY: sigaction(2) reads the current disposition into a zeroed
            // struct, then installs a handler that is async-signal-safe.
            unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut current) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if current.sa_sigaction == libc::SIG_IGN {
                    return Ok(());
                }
                let mut handler: libc::sigaction = std::mem::zeroed();
                handler.sa_sigaction = on_signal as extern "C" fn(c_int) as libc::sighandler_t;
                handler.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut handler.sa_mask);
                let mut previous: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, &handler, &mut previous) != 0 {
                    return Err(io::Error::last_os_error());
                }
                self.previous.push((signal, previous));
            }
            Ok(())
        }

        /// What is typed on the terminal up to the newline (its terminator
        /// included; [`Extent::Line`]) or up to end-of-input
        /// ([`Extent::ToEnd`]), or until a caught signal (then the bytes so
        /// far, which the caller discards). One byte per read(2), so nothing
        /// typed after the line is taken from whatever reads the terminal
        /// next.
        fn read_answer(&self, extent: Extent) -> io::Result<Zeroizing<Vec<u8>>> {
            let mut line = Zeroizing::new(Vec::new());
            loop {
                if CAUGHT.load(Ordering::SeqCst) != 0 {
                    return Ok(line);
                }
                let mut fds = [
                    libc::pollfd {
                        fd: self.tty,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.wake,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: poll(2) over a two-element array, no timeout.
                if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                if fds[1].revents != 0 {
                    // Woken by a signal; the loop's first check returns.
                    drain(self.wake);
                    continue;
                }
                if fds[0].revents & libc::POLLNVAL != 0 {
                    return Err(io::Error::from_raw_os_error(libc::EBADF));
                }
                if fds[0].revents == 0 {
                    continue;
                }
                let mut byte = 0u8;
                // SAFETY: read(2) of one byte into a live stack variable.
                let read = unsafe { libc::read(self.tty, (&mut byte as *mut u8).cast(), 1) };
                match read {
                    0 => return Ok(line),
                    1 => {
                        line.push(byte);
                        if byte == b'\n' && extent == Extent::Line {
                            return Ok(line);
                        }
                    }
                    _ => {
                        let error = io::Error::last_os_error();
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) {
                            continue;
                        }
                        return Err(error);
                    }
                }
            }
        }

        /// Put the terminal and then the signal dispositions back, and return
        /// the signal caught meanwhile, if any. A signal that arrives between
        /// the two is still caught, and reported.
        fn finish(mut self) -> Option<c_int> {
            self.restore();
            match CAUGHT.swap(0, Ordering::SeqCst) {
                0 => None,
                signal => Some(signal),
            }
        }

        fn restore(&mut self) {
            if std::mem::replace(&mut self.restored, true) {
                return;
            }
            // SAFETY: tcsetattr(3) with the settings read in `start`, then
            // sigaction(2) with the dispositions it returned.
            unsafe {
                libc::tcsetattr(self.tty, libc::TCSANOW, &self.saved);
                for (signal, previous) in self.previous.drain(..).rev() {
                    libc::sigaction(signal, &previous, std::ptr::null_mut());
                }
            }
        }
    }

    impl Drop for QuietTerminal {
        /// The error paths (`?` in `start`, a panic) restore too.
        fn drop(&mut self) {
            self.restore();
        }
    }

    /// Test access to the handler, to simulate a signal's delivery without
    /// sending one to the test process.
    #[cfg(test)]
    pub(crate) fn deliver_for_test(signal: c_int) {
        on_signal(signal);
    }
}

#[cfg(windows)]
mod terminal {
    //! The prompt on a Windows console: `ENABLE_ECHO_INPUT` off, restored
    //! by the guard and, on Ctrl-C or Ctrl-Break, by a console control
    //! handler (crate documentation, § Ctrl-C).

    use std::ffi::c_void;
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{FALSE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleCtrlHandler,
        SetConsoleMode,
    };

    use super::{Extent, Secret, read_from};

    /// The console input handle whose mode the prompt changed.
    static INPUT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    /// Its mode before the prompt.
    static SAVED_MODE: AtomicU32 = AtomicU32::new(0);
    /// Whether the mode still has to be restored.
    static ACTIVE: AtomicBool = AtomicBool::new(false);

    /// Put the saved console mode back, once.
    fn restore_mode() {
        if ACTIVE.swap(false, Ordering::SeqCst) {
            // SAFETY: SetConsoleMode on the handle and mode saved by `prompt`.
            unsafe {
                SetConsoleMode(
                    INPUT.load(Ordering::SeqCst),
                    SAVED_MODE.load(Ordering::SeqCst),
                )
            };
        }
    }

    /// Runs on its own thread on Ctrl-C or Ctrl-Break: restore the echo, and
    /// return `FALSE` so the next handler (by default, ending the process)
    /// runs.
    unsafe extern "system" fn on_control(_kind: u32) -> windows_sys::core::BOOL {
        restore_mode();
        FALSE
    }

    /// Restores the mode and removes the control handler when dropped.
    struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            restore_mode();
            // SAFETY: removes the handler `prompt` added.
            unsafe { SetConsoleCtrlHandler(Some(on_control), FALSE) };
        }
    }

    pub(crate) fn prompt(
        stdin: &io::Stdin,
        prompt: &str,
        out: &mut dyn Write,
        extent: Extent,
    ) -> io::Result<Secret> {
        // SAFETY: GetStdHandle and GetConsoleMode with a valid out-pointer.
        let (handle, mode) = unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0u32;
            if handle.is_null()
                || handle == INVALID_HANDLE_VALUE
                || GetConsoleMode(handle, &mut mode) == 0
            {
                (None, 0)
            } else {
                (Some(handle), mode)
            }
        };
        let Some(handle) = handle else {
            // Not a console (an MSYS2 pseudo-terminal): no echo to change.
            out.write_all(prompt.as_bytes())?;
            out.flush()?;
            return read_from(&mut stdin.lock(), extent);
        };
        INPUT.store(handle, Ordering::SeqCst);
        SAVED_MODE.store(mode, Ordering::SeqCst);
        ACTIVE.store(true, Ordering::SeqCst);
        // SAFETY: registers a handler that only restores the console mode.
        unsafe { SetConsoleCtrlHandler(Some(on_control), 1) };
        let guard = Guard;
        // SAFETY: SetConsoleMode on the console input handle.
        if unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let read = out
            .write_all(prompt.as_bytes())
            .and_then(|()| out.flush())
            .and_then(|()| read_from(&mut stdin.lock(), extent));
        drop(guard);
        let _ = out.write_all(b"\n").and_then(|()| out.flush());
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piped_line_loses_only_its_terminator() {
        for (input, expected) in [
            (&b"secret\n"[..], "secret"),
            (b"secret\r\n", "secret"),
            (b"  spaced secret \t\n", "  spaced secret \t"),
            (b"carriage\r\r\n", "carriage\r"),
            (b"no terminator", "no terminator"),
            (b"first\nsecond\n", "first"),
            (b"\n", ""),
            (b"", ""),
        ] {
            let mut reader = io::Cursor::new(input.to_vec());
            let secret = read_line_from(&mut reader).expect("read");
            assert_eq!(secret.as_str(), expected, "input {input:?}");
        }
    }

    #[test]
    fn a_piped_line_leaves_the_next_line_for_the_next_read() {
        let mut reader = io::Cursor::new(b"one\ntwo\r\n".to_vec());
        assert_eq!(read_line_from(&mut reader).expect("first").as_str(), "one");
        assert_eq!(read_line_from(&mut reader).expect("second").as_str(), "two");
    }

    #[test]
    fn a_piped_document_is_read_whole_and_unchanged() {
        for input in [&b"{\n  \"a\": 1\n}\r\n"[..], b"one line", b""] {
            let mut reader = io::Cursor::new(input.to_vec());
            let secret = read_from(&mut reader, Extent::ToEnd).expect("read");
            assert_eq!(secret.as_bytes(), input);
        }
    }

    #[test]
    fn a_piped_answer_that_is_not_utf8_is_refused() {
        let mut reader = io::Cursor::new(b"\xff\xfe\n".to_vec());
        let error = read_line_from(&mut reader).expect_err("not UTF-8");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

/// The terminal path, in process, on a pseudo-terminal this test opens: the
/// prompt reads from its slave side as it reads from a stdin that is a
/// terminal, and the test types on the master side. No signal is sent to the
/// test process: the interruption test calls the handler as the kernel would.
#[cfg(all(test, unix))]
mod terminal_tests {
    use super::Extent;
    use super::terminal::{Outcome, deliver_for_test, prompt_on};
    use nix::pty::{OpenptyResult, openpty};
    use nix::sys::termios::{LocalFlags, tcgetattr};
    use std::io::{Read as _, Write as _};
    use std::os::fd::{AsFd as _, AsRawFd as _};
    use std::time::{Duration, Instant};

    /// Serializes these tests: the prompt's signal state is process-wide.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn echo_is_on(pty: &OpenptyResult) -> bool {
        tcgetattr(pty.slave.as_fd())
            .expect("tcgetattr")
            .local_flags
            .contains(LocalFlags::ECHO)
    }

    /// Wait until the prompt has turned the echo off (it does so before
    /// writing the prompt), so what the test types next is typed "after the
    /// prompt".
    fn wait_for_echo_off(pty: &OpenptyResult) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while echo_is_on(pty) {
            assert!(
                Instant::now() < deadline,
                "the prompt never turned the echo off"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Everything the terminal displayed (its master side), without
    /// blocking.
    fn displayed(master: &mut std::fs::File) -> String {
        let fd = master.as_raw_fd();
        // SAFETY: fcntl(2) on the test's own descriptor.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let mut shown = Vec::new();
        let mut buffer = [0u8; 1024];
        while let Ok(n) = master.read(&mut buffer) {
            if n == 0 {
                break;
            }
            shown.extend_from_slice(&buffer[..n]);
        }
        String::from_utf8_lossy(&shown).into_owned()
    }

    /// Run the prompt on `pty`'s slave in a thread, type `typed` once the
    /// echo is off (calling `after_typing` then), and return the outcome,
    /// what the prompt wrote to its output, and what the terminal showed.
    fn run(
        pty: &OpenptyResult,
        typed: &[u8],
        after_typing: impl FnOnce(),
    ) -> (std::io::Result<Outcome>, String, String) {
        run_for(pty, Extent::Line, typed, after_typing)
    }

    /// [`run`] for a prompt that reads `extent`.
    fn run_for(
        pty: &OpenptyResult,
        extent: Extent,
        typed: &[u8],
        after_typing: impl FnOnce(),
    ) -> (std::io::Result<Outcome>, String, String) {
        let slave = pty.slave.try_clone().expect("dup the slave");
        let prompting = std::thread::spawn(move || {
            let mut out = Vec::new();
            let outcome = prompt_on(slave.as_fd(), "Test secret: ", &mut out, extent);
            (outcome, String::from_utf8(out).expect("UTF-8 output"))
        });
        wait_for_echo_off(pty);
        let mut master = std::fs::File::from(pty.master.try_clone().expect("dup the master"));
        master.write_all(typed).expect("type");
        after_typing();
        let (outcome, out) = prompting.join().expect("prompt thread");
        let shown = displayed(&mut master);
        (outcome, out, shown)
    }

    #[test]
    fn a_secret_typed_on_a_terminal_is_not_echoed_and_echo_comes_back() {
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pty = openpty(None, None).expect("openpty");
        assert!(echo_is_on(&pty), "a new terminal echoes");
        let (outcome, out, shown) = run(&pty, b" typed secret \n", || {});
        match outcome.expect("prompt") {
            Outcome::Answer(secret) => assert_eq!(secret.as_str(), " typed secret "),
            other => panic!("expected an answer, got {other:?}"),
        }
        assert!(
            !shown.contains("typed secret"),
            "the terminal showed {shown:?}"
        );
        assert_eq!(
            out, "Test secret: \n",
            "the prompt, then a newline after the answer"
        );
        assert!(echo_is_on(&pty), "the echo is back after the answer");
    }

    #[test]
    fn end_of_input_at_the_prompt_restores_the_echo() {
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pty = openpty(None, None).expect("openpty");
        // VEOF (Ctrl-D) at the start of a line: read(2) returns 0.
        let (outcome, out, _) = run(&pty, b"\x04", || {});
        match outcome.expect("prompt") {
            Outcome::Answer(secret) => assert_eq!(secret.as_str(), ""),
            other => panic!("expected an empty answer, got {other:?}"),
        }
        assert_eq!(out, "Test secret: \n");
        assert!(echo_is_on(&pty), "the echo is back after end-of-input");
    }

    #[test]
    fn a_signal_at_the_prompt_restores_the_echo_and_is_reported() {
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pty = openpty(None, None).expect("openpty");
        // Half a secret, no Enter: then the signal, as Ctrl-C would send it.
        let (outcome, out, shown) = run(&pty, b"half-typed", || deliver_for_test(libc::SIGINT));
        match outcome.expect("prompt") {
            Outcome::Interrupted(signal) => assert_eq!(signal, libc::SIGINT),
            other => panic!("expected an interruption, got {other:?}"),
        }
        assert!(
            !shown.contains("half-typed"),
            "the terminal showed {shown:?}"
        );
        assert_eq!(out, "Test secret: \n");
        assert!(echo_is_on(&pty), "the echo is back after the interruption");
    }

    /// A document pasted at a [`super::read_secret_to_end`] prompt: every
    /// line up to end-of-input (VEOF at the start of a line) is the answer,
    /// as typed; nothing of it is shown; the echo comes back.
    #[test]
    fn a_document_typed_on_a_terminal_is_read_to_the_end_without_echo() {
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pty = openpty(None, None).expect("openpty");
        let (outcome, out, shown) = run_for(
            &pty,
            Extent::ToEnd,
            b"{\"token\":\n \"doc-secret-1\"}\n\x04",
            || {},
        );
        match outcome.expect("prompt") {
            Outcome::Answer(secret) => {
                assert_eq!(secret.as_str(), "{\"token\":\n \"doc-secret-1\"}\n");
            }
            other => panic!("expected an answer, got {other:?}"),
        }
        assert!(
            !shown.contains("doc-secret-1") && !shown.contains("token"),
            "the terminal showed {shown:?}"
        );
        assert_eq!(out, "Test secret: \n");
        assert!(echo_is_on(&pty), "the echo is back after end-of-input");
    }

    #[test]
    fn the_terminal_settings_are_restored_exactly() {
        let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pty = openpty(None, None).expect("openpty");
        let before = tcgetattr(pty.slave.as_fd()).expect("tcgetattr");
        let (outcome, _, _) = run(&pty, b"x\n", || {});
        outcome.expect("prompt");
        let after = tcgetattr(pty.slave.as_fd()).expect("tcgetattr");
        assert_eq!(before.local_flags, after.local_flags);
        assert_eq!(before.input_flags, after.input_flags);
        assert_eq!(before.output_flags, after.output_flags);
        assert_eq!(before.control_chars, after.control_chars);
    }
}
