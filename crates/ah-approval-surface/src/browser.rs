// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Chromium that hosts an approval request's surface, and its debugging
//! pipe (APR-AREQ6 of `specs/Interactive-Login-Requests.md`: "The surface
//! browser is owned by the server that guards it and is driven over a pipe,
//! never over a debugging port another local process could open").
//!
//! The browser is started with `--remote-debugging-pipe` and the browser's
//! ends of two anonymous channels on its file descriptors 3 (commands in) and
//! 4 (replies out)
//! (<https://peter.sh/experiments/chromium-command-line-switches/#remote-debugging-pipe>).
//! The other ends ([`ServerPipeEnds`]) are held by the server, which speaks the
//! protocol over them ([`crate::cdp::CdpConnection`]). The channel has no name
//! and no file names a port, so the agent's user has nothing to connect to.
//! [`refuse_debugging_port`] keeps a debugging port off the command line
//! whatever the caller adds to it.
//!
//! The "pipe" is a pair of connected Unix stream sockets
//! (`socketpair(2)`), which Chromium reads and writes on 3 and 4 as it would a
//! pipe, and not a `pipe(2)`: on Linux another process of the same user can
//! open `/proc/<pid>/fd/<n>` of a pipe end held by a dumpable process and get
//! a descriptor on that very pipe, but opening a socket's `/proc` entry fails
//! (`ENXIO`, <https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html>). So
//! no window, not even the one between the browser's `exec` and its preload
//! making it non-dumpable, lets another process take an end. Both holders are
//! non-dumpable on top of that ([`crate::nodump`]): the server
//! ([`debugging_pipe`]) and the browser ([`ChildPipeEnds::install`]), which
//! also keeps a process of the same user from attaching to either or reading
//! its memory.
//!
//! Two ways to start one:
//!
//! - [`SurfaceBrowser::launch`]: the server starts the browser as its own
//!   child (the headless surface of the tests, and any host that needs no
//!   separate display process).
//! - [`debugging_pipe`] + [`ChildPipeEnds::pass_to`] on another process's
//!   command: the daemon passes the browser's ends to `ah desktop
//!   login-session --approval-surface`, which provides the nested display and
//!   the remote view and starts the browser with
//!   [`ChildPipeEnds::from_inherited`] + [`ChildPipeEnds::install`]. The
//!   browser inherits the very channel the daemon holds the other end of; the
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
    /// The browser is not non-dumpable, so another process of the same user
    /// could inspect it; it is not driven (APR-AREQ6).
    #[error(
        "the surface browser is not non-dumpable, so another process of the user could read it \
         (APR-AREQ6); it is not driven: {0}"
    )]
    Dumpable(String),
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
/// fd 3) and what it writes replies to (its fd 4), each a Unix stream socket.
/// Close-on-exec until [`Self::install`] or [`Self::pass_to`] places them on a
/// command.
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

/// A fresh debugging pipe: the browser's ends and the server's ends, two
/// connected pairs of Unix stream sockets (see the module documentation for
/// why not `pipe(2)`). Every descriptor is close-on-exec, so none leaks into
/// another child.
///
/// It first makes this process non-dumpable
/// ([`crate::nodump::make_process_non_dumpable`]): whatever process holds the
/// server's ends, the daemon or a test, another process of the user can then
/// neither attach to it nor read its `/proc/<pid>` entries. A process that
/// cannot be made non-dumpable gets no pipe.
#[cfg(unix)]
pub fn debugging_pipe() -> std::io::Result<(ChildPipeEnds, ServerPipeEnds)> {
    crate::nodump::make_process_non_dumpable()?;
    let (browser_reads, server_commands) = std::os::unix::net::UnixStream::pair()?;
    let (server_replies, browser_writes) = std::os::unix::net::UnixStream::pair()?;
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
    /// open and a socket ([`debugging_pipe`]). They are then moved
    /// to close-on-exec copies and 3 and 4 are closed, so the processes this
    /// one starts before the browser (a compositor, a VNC server) never inherit
    /// them. Call it once, before anything else opens descriptors meant to
    /// survive.
    #[allow(unsafe_code)]
    pub fn from_inherited() -> Result<Self, BrowserError> {
        use std::os::fd::{FromRawFd, OwnedFd};

        for fd in [BROWSER_READ_FD, BROWSER_WRITE_FD] {
            check_inherited_end(fd)?;
        }
        // SAFETY: both descriptors were just checked to be open sockets that no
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
    /// spawned, and nothing else: for a process that hands them on to the
    /// browser (the daemon starting `ah desktop login-session`). The ends stay
    /// open in this process until `command` is dropped (after spawning it),
    /// and are inherited by that one child only.
    pub fn pass_to(self, command: &mut std::process::Command) {
        self.place(command, None);
    }

    /// Start the browser `command` on these ends: on its file descriptors 3
    /// and 4, and, on Linux, preloading the object that makes it non-dumpable
    /// before its `main` runs ([`crate::nodump`]; the sealed memfd on
    /// [`crate::nodump::PRELOAD_FD`] and `LD_PRELOAD` naming it ahead of any
    /// preload `command` would otherwise get). Fails when the preload cannot
    /// be prepared: a surface browser is never started dumpable.
    pub fn install(self, command: &mut std::process::Command) -> std::io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            let memfd = crate::nodump::preload_memfd()?;
            let key = std::ffi::OsStr::new("LD_PRELOAD");
            // The preload `command` would otherwise get: its own override, or
            // this process's. (No surface command clears its environment;
            // `Command::get_env_clear` is not stable.)
            let existing = match command.get_envs().find(|(name, _)| *name == key) {
                Some((_, value)) => value.map(std::ffi::OsStr::to_os_string),
                None => std::env::var_os(key),
            };
            command.env(key, crate::nodump::chained_ld_preload(existing.as_deref()));
            self.place(command, Some(memfd));
        }
        #[cfg(not(target_os = "linux"))]
        self.place(command, None);
        Ok(())
    }

    /// Place the ends on 3 and 4, and `preload` (a descriptor of this process
    /// that outlives `command`) on [`crate::nodump::PRELOAD_FD`].
    #[allow(unsafe_code)]
    fn place(self, command: &mut std::process::Command, preload: Option<std::os::fd::RawFd>) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let Self { reads, writes } = self;
        // SAFETY: the closure runs in the forked child before `exec` and calls
        // only the async-signal-safe `fcntl` and `dup2`. It first moves every
        // descriptor above 9 (close-on-exec copies), so placing one can never
        // clobber another that already sits on a target number; `dup2` clears
        // close-on-exec on the copies it makes, and the preload's is cleared
        // explicitly in case its copy already was the target.
        // <https://man7.org/linux/man-pages/man7/signal-safety.7.html>
        unsafe {
            command.pre_exec(move || {
                let read = libc::fcntl(reads.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10);
                let write = libc::fcntl(writes.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10);
                if read < 0 || write < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let preload_copy = match preload {
                    Some(fd) => {
                        let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10);
                        if copy < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Some(copy)
                    }
                    None => None,
                };
                if libc::dup2(read, BROWSER_READ_FD) < 0 || libc::dup2(write, BROWSER_WRITE_FD) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(copy) = preload_copy {
                    let target = crate::nodump::PRELOAD_FD;
                    if libc::dup2(copy, target) < 0 || libc::fcntl(target, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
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

/// Check that `fd` is an open socket, as [`debugging_pipe`] makes the ends,
/// without taking it.
#[cfg(unix)]
#[allow(unsafe_code)]
fn check_inherited_end(fd: i32) -> Result<(), BrowserError> {
    // SAFETY: `fcntl(F_GETFL)` and `fstat` only inspect a descriptor number;
    // on one that is not open they fail with EBADF.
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
    if stat.st_mode & libc::S_IFMT != libc::S_IFSOCK {
        return Err(BrowserError::NoInheritedPipe(format!(
            "fd {fd} is not a socket"
        )));
    }
    Ok(())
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
        browser.install(&mut command)?;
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
    ///
    /// The browser is driven only once it is confirmed non-dumpable
    /// ([`crate::nodump`]): after the attach, when the browser has answered
    /// and so its final image's preload constructor has run (a wrapper
    /// script's interpreter runs it too, before its `exec`), and only while
    /// nothing traces it. One that is not is killed and refused
    /// ([`BrowserError::Dumpable`]).
    pub async fn driver(
        &self,
        wait: std::time::Duration,
    ) -> Result<crate::cdp::CdpPageDriver, BrowserError> {
        let driver = crate::cdp::CdpPageDriver::attach(self.connection(), wait).await?;
        self.confirm_non_dumpable()?;
        Ok(driver)
    }

    /// Refuse a browser that is not non-dumpable and untraced
    /// ([`crate::nodump::confirm_surface_browser`]), killing it.
    #[allow(unsafe_code)]
    fn confirm_non_dumpable(&self) -> Result<(), BrowserError> {
        if !cfg!(target_os = "linux") {
            return Ok(());
        }
        let Some(pid) = self.pid() else {
            return Err(BrowserError::Dumpable("the browser has exited".to_string()));
        };
        let Err(why) = crate::nodump::confirm_surface_browser(pid) else {
            return Ok(());
        };
        // SAFETY: `pid` is this server's own child, not yet waited for (the
        // `Child` is held), so the number names that process.
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        Err(BrowserError::Dumpable(why))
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

    /// Whether `fd` is open (`Some`) and a socket (`true`), read from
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
        Some(target.to_string_lossy().starts_with("socket:"))
    }

    /// Only a socket is taken for an end: a pipe (what a parent predating the
    /// socket ends would pass), a file or a closed number is refused.
    #[cfg(unix)]
    #[test]
    fn an_inherited_end_must_be_a_socket() {
        use std::os::fd::AsRawFd;
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        check_inherited_end(socket.as_raw_fd()).expect("a socket is an end");
        let (pipe_reads, _pipe_writes) = std::io::pipe().unwrap();
        assert!(matches!(
            check_inherited_end(pipe_reads.as_raw_fd()),
            Err(BrowserError::NoInheritedPipe(why)) if why.contains("not a socket")
        ));
        let file = tempfile::tempfile().unwrap();
        assert!(check_inherited_end(file.as_raw_fd()).is_err());
        drop(file);
        assert!(check_inherited_end(1_000_000).is_err());
    }

    /// `sleep` from `PATH`, a stand-in for the browser that only has to live.
    #[cfg(target_os = "linux")]
    fn sleeper() -> std::process::Command {
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        command
    }

    /// Kills and reaps a child on drop.
    #[cfg(target_os = "linux")]
    struct Reaped(std::process::Child);

    #[cfg(target_os = "linux")]
    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Wait until `pid`'s state settles past `exec` (the preload constructor
    /// runs before `main`, so a few milliseconds), then read it.
    #[cfg(target_os = "linux")]
    fn settled_non_dumpable(pid: u32) -> Option<bool> {
        let mut last = None;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            last = crate::nodump::process_is_non_dumpable(pid).unwrap();
            // `/proc/<pid>/cmdline` names `sleep` once the new image runs.
            let image = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            if image.windows(5).any(|w| w == b"sleep") && last.is_some() {
                break;
            }
        }
        last
    }

    /// A child started on the browser's ends with [`ChildPipeEnds::install`]
    /// is non-dumpable from before its `main`: another process of the user
    /// can read none of its `/proc` entries. One handed the ends with
    /// [`ChildPipeEnds::pass_to`] (which the daemon uses for `login-session`,
    /// a process that makes itself non-dumpable) is not changed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_started_with_the_preload_is_non_dumpable() {
        let (browser, _server) = debugging_pipe().expect("pipe");
        let mut command = sleeper();
        browser.install(&mut command).expect("install");
        let child = Reaped(command.spawn().expect("spawn sleep"));
        drop(command);
        let pid = child.0.id();
        assert_eq!(
            settled_non_dumpable(pid),
            Some(true),
            "the preload made it non-dumpable"
        );
        let fd3 = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/proc/{pid}/fd/3"));
        assert!(fd3.is_err(), "its fd 3 cannot be opened through /proc");

        let (browser, _server) = debugging_pipe().expect("pipe");
        let mut command = sleeper();
        browser.pass_to(&mut command);
        let plain = Reaped(command.spawn().expect("spawn sleep"));
        drop(command);
        assert_eq!(settled_non_dumpable(plain.0.id()), Some(false));
        // Even a dumpable holder's ends are sockets, which /proc cannot open.
        let error = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/proc/{}/fd/3", plain.0.id()))
            .expect_err("a socket's /proc entry cannot be opened");
        assert_eq!(error.raw_os_error(), Some(libc::ENXIO), "{error}");
    }

    /// The browser's `LD_PRELOAD` names the preload first and keeps the one
    /// the command (or else this process) would have given it.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_existing_ld_preload_is_kept_after_ours() {
        let (browser, _server) = debugging_pipe().expect("pipe");
        let mut command = std::process::Command::new("true");
        command.env("LD_PRELOAD", "/opt/shim.so");
        browser.install(&mut command).expect("install");
        let value = command
            .get_envs()
            .find(|(key, _)| *key == "LD_PRELOAD")
            .and_then(|(_, value)| value)
            .expect("LD_PRELOAD set");
        assert_eq!(
            value,
            std::ffi::OsStr::new("/proc/self/fd/201:/opt/shim.so")
        );

        let (browser, _server) = debugging_pipe().expect("pipe");
        let mut command = std::process::Command::new("true");
        command.env_remove("LD_PRELOAD");
        browser.install(&mut command).expect("install");
        let value = command
            .get_envs()
            .find(|(key, _)| *key == "LD_PRELOAD")
            .and_then(|(_, value)| value)
            .expect("LD_PRELOAD set");
        assert_eq!(value, std::ffi::OsStr::new("/proc/self/fd/201"));
    }
}
