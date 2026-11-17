// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Chromium that hosts an approval request's surface, and its debugging
//! pipe (APR-AREQ6 of `specs/Interactive-Login-Requests.md`: "The surface
//! browser is owned by the server that guards it and is driven over a pipe,
//! never over a debugging port another local process could open").
//!
//! The browser is started with `--remote-debugging-pipe` and the browser's
//! ends of two anonymous pipes on its file descriptors 3 (commands in) and 4
//! (replies out)
//! (<https://peter.sh/experiments/chromium-command-line-switches/#remote-debugging-pipe>).
//! The other ends ([`ServerPipeEnds`]) are held by the server, which speaks the
//! protocol over them ([`crate::cdp::CdpConnection`]). A pipe has no name: no
//! other process can open it, and no file names a port, so the agent's user
//! has nothing to connect to. [`refuse_debugging_port`] keeps a debugging port
//! off the command line whatever the caller adds to it.
//!
//! Two ways to start one:
//!
//! - [`SurfaceBrowser::launch`]: the server starts the browser as its own
//!   child (the headless surface of the tests, and any host that needs no
//!   separate display process).
//! - [`debugging_pipe`] + [`ChildPipeEnds::install`] on another process's
//!   command: the daemon passes the browser's ends to `ah desktop
//!   login-session --approval-surface`, which provides the nested display and
//!   the remote view and starts the browser with
//!   [`ChildPipeEnds::from_inherited`] + [`ChildPipeEnds::install`]. The
//!   browser inherits the very pipe the daemon holds the other end of; the
//!   login-session process never speaks on it.
//!
//! Only Unix hosts have this: the descriptors are placed with `dup2(2)` before
//! `exec`. The surface's display host is Linux-only (`ah desktop
//! login-session`), so nothing else needs it today.

use std::path::{Path, PathBuf};

/// The switch that makes Chromium speak the DevTools Protocol on file
/// descriptors 3 and 4.
pub const DEBUGGING_PIPE_FLAG: &str = "--remote-debugging-pipe";

/// The file descriptor the browser reads protocol messages from.
pub const BROWSER_READ_FD: i32 = 3;
/// The file descriptor the browser writes protocol messages to.
pub const BROWSER_WRITE_FD: i32 = 4;

/// The file Chromium writes into its user-data directory when it listens on a
/// debugging port. A surface browser never writes it; a stale one from an
/// older run is removed before launch ([`remove_stale_devtools_port_file`]).
pub const DEVTOOLS_ACTIVE_PORT_FILE: &str = "DevToolsActivePort";

/// Why a surface browser could not be started.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    /// The command line asks for a debugging port or address.
    #[error("a surface browser is driven over its pipe only; refused switch '{0}'")]
    DebuggingPortRefused(String),
    /// The inherited descriptors are not the debugging pipe.
    #[error("no debugging pipe on file descriptors 3 and 4: {0}")]
    NoInheritedPipe(String),
    /// The browser could not be started or reached.
    #[error("the surface browser: {0}")]
    Io(#[from] std::io::Error),
    /// The browser started but opened no page that could be driven.
    #[error("the surface browser: {0}")]
    Driver(#[from] crate::driver::DriverError),
}

/// Refuse any switch that would open a debugging endpoint other than the pipe:
/// `--remote-debugging-port`, `--remote-debugging-address` and
/// `--remote-debugging-socket-name` (Android's), in either spelling
/// (`--switch=value` or `--switch value`).
pub fn refuse_debugging_port<S: AsRef<str>>(args: &[S]) -> Result<(), BrowserError> {
    for arg in args {
        let arg = arg.as_ref();
        let name = arg.split('=').next().unwrap_or(arg).trim();
        if matches!(
            name,
            "--remote-debugging-port"
                | "--remote-debugging-address"
                | "--remote-debugging-socket-name"
        ) {
            return Err(BrowserError::DebuggingPortRefused(name.to_string()));
        }
    }
    Ok(())
}

/// The switches every surface browser runs with, in front of the caller's own
/// and the start page: the debugging pipe, the user-data directory, the window
/// identity the screen-activity exclusions recognise (`window_class`, X11
/// `WM_CLASS` / Wayland `app_id`; `None` for a headless test browser), a
/// profile that never touches the desktop keyring, and a quiet first run.
///
/// `--password-store=basic` keeps Chromium off the Secret Service / KWallet.
/// Without it, a browser on a Linux desktop whose login keyring is locked asks
/// the keyring to unlock (`org.freedesktop.Secret.Service.Unlock`, then
/// `Prompt`) before it opens its cookie store, and every request it makes
/// waits for the cookie store: the page connects to its server and never sends
/// a request, unattended, until someone answers a keyring prompt (seen on
/// home-pc, 2026-11-14, as real-Chromium tests finding no fixture elements;
/// <https://chromium.googlesource.com/chromium/src/+/main/docs/linux/password_storage.md>).
/// The surface's profile is the server's own and holds nothing the keyring
/// would protect.
pub fn surface_browser_args(
    user_data_dir: &Path,
    window_class: Option<&str>,
    extra: &[String],
    start_url: &str,
) -> Result<Vec<String>, BrowserError> {
    refuse_debugging_port(extra)?;
    let mut args = vec![
        DEBUGGING_PIPE_FLAG.to_string(),
        format!("--user-data-dir={}", user_data_dir.display()),
        "--password-store=basic".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
    ];
    if let Some(class) = window_class {
        args.push(format!("--class={class}"));
    }
    args.extend(extra.iter().cloned());
    args.push(start_url.to_string());
    Ok(args)
}

/// Remove a `DevToolsActivePort` file an older, port-driven run left in
/// `user_data_dir`: it would name a port, and the browser started now never
/// listens on one.
pub fn remove_stale_devtools_port_file(user_data_dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(user_data_dir.join(DEVTOOLS_ACTIVE_PORT_FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The browser's ends of a debugging pipe: what it reads commands from (its
/// fd 3) and what it writes replies to (its fd 4). Close-on-exec until
/// [`Self::install`] places them on a command.
#[cfg(unix)]
#[derive(Debug)]
pub struct ChildPipeEnds {
    reads: std::os::fd::OwnedFd,
    writes: std::os::fd::OwnedFd,
}

/// The server's ends of a debugging pipe: where it writes commands, and where
/// it reads replies ([`crate::cdp::CdpConnection::open`]).
#[cfg(unix)]
#[derive(Debug)]
pub struct ServerPipeEnds {
    /// Written by the server, read by the browser on its fd 3.
    pub commands: std::os::fd::OwnedFd,
    /// Written by the browser on its fd 4, read by the server.
    pub replies: std::os::fd::OwnedFd,
}

/// A fresh debugging pipe: the browser's ends and the server's ends. Every
/// descriptor is close-on-exec, so none leaks into another child.
#[cfg(unix)]
pub fn debugging_pipe() -> std::io::Result<(ChildPipeEnds, ServerPipeEnds)> {
    let (browser_reads, server_commands) = std::io::pipe()?;
    let (server_replies, browser_writes) = std::io::pipe()?;
    Ok((
        ChildPipeEnds {
            reads: browser_reads.into(),
            writes: browser_writes.into(),
        },
        ServerPipeEnds {
            commands: server_commands.into(),
            replies: server_replies.into(),
        },
    ))
}

#[cfg(unix)]
impl ChildPipeEnds {
    /// The debugging pipe a parent placed on this process's file descriptors 3
    /// (read end) and 4 (write end), as the daemon does for `ah desktop
    /// login-session --approval-surface`.
    ///
    /// Both descriptors are checked before anything takes them: each must be
    /// open, a pipe (FIFO), and open in the right direction. They are then moved
    /// to close-on-exec copies and 3 and 4 are closed, so the processes this
    /// one starts before the browser (a compositor, a VNC server) never inherit
    /// them. Call it once, before anything else opens descriptors meant to
    /// survive.
    #[allow(unsafe_code)]
    pub fn from_inherited() -> Result<Self, BrowserError> {
        use std::os::fd::{FromRawFd, OwnedFd};

        for (fd, wanted, what) in [
            (BROWSER_READ_FD, libc::O_RDONLY, "the read end"),
            (BROWSER_WRITE_FD, libc::O_WRONLY, "the write end"),
        ] {
            // SAFETY: `fcntl(F_GETFL)` and `fstat` only inspect a descriptor
            // number; on one that is not open they fail with EBADF.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(BrowserError::NoInheritedPipe(format!(
                    "fd {fd} is not open"
                )));
            }
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: `stat` is a valid out-pointer for one `struct stat`.
            if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
                return Err(BrowserError::NoInheritedPipe(format!(
                    "fd {fd} cannot be inspected"
                )));
            }
            // SAFETY: `fstat` succeeded, so it initialised the struct.
            let stat = unsafe { stat.assume_init() };
            if stat.st_mode & libc::S_IFMT != libc::S_IFIFO {
                return Err(BrowserError::NoInheritedPipe(format!(
                    "fd {fd} is not a pipe"
                )));
            }
            if flags & libc::O_ACCMODE != wanted {
                return Err(BrowserError::NoInheritedPipe(format!(
                    "fd {fd} is not {what} of a pipe"
                )));
            }
        }
        // SAFETY: both descriptors were just checked to be open pipes that no
        // other object of this process owns: they were placed by the parent
        // before `exec`, and nothing in this process opens fd 3 or 4 while
        // they are taken (a new descriptor gets the lowest free number).
        let (reads, writes) = unsafe {
            (
                OwnedFd::from_raw_fd(BROWSER_READ_FD),
                OwnedFd::from_raw_fd(BROWSER_WRITE_FD),
            )
        };
        // `try_clone` duplicates with F_DUPFD_CLOEXEC; dropping the originals
        // closes 3 and 4.
        let ends = Self {
            reads: reads.try_clone()?,
            writes: writes.try_clone()?,
        };
        drop((reads, writes));
        Ok(ends)
    }

    /// Place these ends on `command`'s file descriptors 3 and 4 when it is
    /// spawned. The ends stay open in this process until `command` is dropped
    /// (after spawning it), and are inherited by that one child only.
    #[allow(unsafe_code)]
    pub fn install(self, command: &mut std::process::Command) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let Self { reads, writes } = self;
        // SAFETY: the closure runs in the forked child before `exec` and calls
        // only the async-signal-safe `fcntl` and `dup2`. It first moves both
        // descriptors above 9 (close-on-exec copies), so placing one on fd 3
        // can never clobber the other when it already is fd 3 or 4; `dup2`
        // clears close-on-exec on the copies it makes.
        // <https://man7.org/linux/man-pages/man7/signal-safety.7.html>
        unsafe {
            command.pre_exec(move || {
                let read = libc::fcntl(reads.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10);
                let write = libc::fcntl(writes.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10);
                if read < 0 || write < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(read, BROWSER_READ_FD) < 0 || libc::dup2(write, BROWSER_WRITE_FD) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// The two descriptors, for a test that plays the browser.
    #[cfg(test)]
    pub(crate) fn into_fds(self) -> (std::os::fd::OwnedFd, std::os::fd::OwnedFd) {
        (self.reads, self.writes)
    }
}

/// How to start a surface browser as the server's own child.
#[derive(Debug, Clone)]
pub struct SurfaceBrowserLaunch {
    /// The Chromium-family executable.
    pub executable: PathBuf,
    /// The user-data directory (the caller owns it).
    pub user_data_dir: PathBuf,
    /// The page the browser opens.
    pub start_url: String,
    /// The window identity (see [`surface_browser_args`]).
    pub window_class: Option<String>,
    /// Further switches (a display's, `--headless=new` for a test). A
    /// debugging port among them is refused.
    pub extra_args: Vec<String>,
    /// Environment overrides: a value to set, or `None` to remove.
    pub env: Vec<(String, Option<String>)>,
}

/// A surface browser the server started, with the connection over its pipe.
/// Dropping it closes the pipe and kills the browser.
#[derive(Debug)]
pub struct SurfaceBrowser {
    child: tokio::process::Child,
    connection: std::sync::Arc<crate::cdp::CdpConnection>,
}

impl SurfaceBrowser {
    /// Start the browser per `launch`, driven over a fresh debugging pipe.
    /// Must be called inside a Tokio runtime.
    #[cfg(unix)]
    pub fn launch(launch: &SurfaceBrowserLaunch) -> Result<Self, BrowserError> {
        let args = surface_browser_args(
            &launch.user_data_dir,
            launch.window_class.as_deref(),
            &launch.extra_args,
            &launch.start_url,
        )?;
        remove_stale_devtools_port_file(&launch.user_data_dir)?;
        let (browser, server) = debugging_pipe()?;
        let mut command = std::process::Command::new(&launch.executable);
        command
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        for (key, value) in &launch.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        browser.install(&mut command);
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let child = command.spawn()?;
        // The browser's ends were moved into `command`, dropped above: only the
        // browser holds them now, so its exit closes the pipe.
        let connection = crate::cdp::CdpConnection::open(server)?;
        Ok(Self { child, connection })
    }

    /// The debugging pipe needs file descriptors 3 and 4 of a Unix child.
    #[cfg(not(unix))]
    pub fn launch(_launch: &SurfaceBrowserLaunch) -> Result<Self, BrowserError> {
        Err(BrowserError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "a surface browser is driven over a debugging pipe, which needs a Unix host",
        )))
    }

    /// The browser's process id, while it runs.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// The connection over the browser's pipe, to hand to the server's
    /// surface registry.
    pub fn connection(&self) -> std::sync::Arc<crate::cdp::CdpConnection> {
        std::sync::Arc::clone(&self.connection)
    }

    /// A driver attached to the browser's first page, waiting up to `wait` for
    /// the browser to open it.
    pub async fn driver(
        &self,
        wait: std::time::Duration,
    ) -> Result<crate::cdp::CdpPageDriver, BrowserError> {
        Ok(crate::cdp::CdpPageDriver::attach(self.connection(), wait).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_debugging_port_is_refused_in_either_spelling() {
        for args in [
            vec!["--remote-debugging-port=0".to_string()],
            vec!["--remote-debugging-port".to_string(), "9222".to_string()],
            vec!["--remote-debugging-address=127.0.0.1".to_string()],
            vec!["--remote-debugging-socket-name=x".to_string()],
        ] {
            assert!(
                matches!(
                    refuse_debugging_port(&args),
                    Err(BrowserError::DebuggingPortRefused(_))
                ),
                "{args:?}"
            );
            assert!(surface_browser_args(Path::new("/p"), None, &args, "about:blank").is_err());
        }
        assert!(refuse_debugging_port(&["--remote-debugging-pipe", "--headless=new"]).is_ok());
    }

    #[test]
    fn the_command_line_has_the_pipe_the_window_identity_and_the_start_page_last() {
        let args = surface_browser_args(
            Path::new("/profiles/p"),
            Some("ah-approval-surface-7"),
            &["--ozone-platform=wayland".to_string()],
            "https://shop.example.test/checkout",
        )
        .unwrap();
        assert_eq!(args[0], DEBUGGING_PIPE_FLAG);
        assert!(args.contains(&"--user-data-dir=/profiles/p".to_string()));
        assert!(args.contains(&"--class=ah-approval-surface-7".to_string()));
        assert!(args.contains(&"--ozone-platform=wayland".to_string()));
        assert_eq!(args.last().unwrap(), "https://shop.example.test/checkout");
        assert!(!args.iter().any(|a| a.starts_with("--remote-debugging-port")));
    }

    /// A surface browser never waits on the desktop keyring: with a locked
    /// login keyring that wait never ends and no page loads.
    #[test]
    fn the_command_line_keeps_the_browser_off_the_desktop_keyring() {
        let args =
            surface_browser_args(Path::new("/profiles/p"), None, &[], "about:blank").unwrap();
        assert!(
            args.contains(&"--password-store=basic".to_string()),
            "{args:?}"
        );
    }

    #[test]
    fn a_stale_port_file_is_removed_and_a_missing_one_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        remove_stale_devtools_port_file(dir.path()).unwrap();
        std::fs::write(
            dir.path().join(DEVTOOLS_ACTIVE_PORT_FILE),
            "9222\n/devtools/x",
        )
        .unwrap();
        remove_stale_devtools_port_file(dir.path()).unwrap();
        assert!(!dir.path().join(DEVTOOLS_ACTIVE_PORT_FILE).exists());
    }

    /// Without a parent that placed a pipe on 3 and 4, taking them fails and
    /// leaves whatever is there alone.
    #[cfg(unix)]
    #[test]
    fn inherited_ends_are_refused_unless_they_are_the_pipe() {
        // The test process's fds 3 and 4 are whatever the harness opened (or
        // nothing); neither is a pipe placed for a browser in both directions.
        let before_3 = fd_kind(BROWSER_READ_FD);
        let before_4 = fd_kind(BROWSER_WRITE_FD);
        if let (Some(true), Some(true)) = (before_3, before_4) {
            // A harness that happens to hold pipes there cannot be told apart
            // from a parent's pipe; nothing to assert then.
            return;
        }
        assert!(ChildPipeEnds::from_inherited().is_err());
        assert_eq!(
            fd_kind(BROWSER_READ_FD),
            before_3,
            "fd 3 was left as it was"
        );
        assert_eq!(
            fd_kind(BROWSER_WRITE_FD),
            before_4,
            "fd 4 was left as it was"
        );
    }

    /// Whether `fd` is open (`Some`) and a FIFO (`true`), read from
    /// `/proc/self/fd` (or `/dev/fd`) without touching the descriptor.
    #[cfg(unix)]
    fn fd_kind(fd: i32) -> Option<bool> {
        let link = Path::new("/proc/self/fd").join(fd.to_string());
        let link = if link.exists() {
            link
        } else {
            Path::new("/dev/fd").join(fd.to_string())
        };
        let target = std::fs::read_link(&link).ok()?;
        Some(target.to_string_lossy().starts_with("pipe:"))
    }
}
