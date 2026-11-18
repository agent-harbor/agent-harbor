// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-dumpable processes for the approval surface (APR-AREQ6 of
//! `specs/Interactive-Login-Requests.md`, milestone AQ10).
//!
//! On Linux another process of the same user may open a process's
//! `/proc/<pid>/fd/<n>` (a new descriptor on the same pipe or file), read its
//! `environ` and `mem`, or attach to it with `ptrace(2)`, unless that process is
//! **non-dumpable** (`PR_SET_DUMPABLE` 0): then its `/proc/<pid>` entries are
//! owned by root and every such access needs `CAP_SYS_PTRACE`
//! (<https://man7.org/linux/man-pages/man2/pr_set_dumpable.2const.html>,
//! <https://man7.org/linux/man-pages/man5/proc_pid.5.html>, "ptrace access
//! mode checking" in <https://man7.org/linux/man-pages/man2/ptrace.2.html>).
//! Yama's `ptrace_scope=1` restricts only attaching, not these reads.
//!
//! Two processes hold the surface browser's debugging channel:
//!
//! - **the server** that drives it: [`make_process_non_dumpable`], called by
//!   [`crate::browser::debugging_pipe`] before it creates any end (and by the
//!   daemon at startup where it provisions surfaces);
//! - **the browser**: `execve(2)` makes a process dumpable again, so the server
//!   cannot do it from outside. [`crate::browser::ChildPipeEnds::install`]
//!   preloads a small shared object ([`PRELOAD_FD`]) whose constructor sets
//!   it before the browser's `main` runs, and exits if it cannot
//!   (`preload/nodump_preload.c`, compiled by `build.rs`).
//!
//! The object is embedded in this crate and handed to the browser as a sealed
//! memfd (`memfd_create(2)`, `F_SEAL_WRITE`;
//! <https://man7.org/linux/man-pages/man2/memfd_create.2.html>), named in
//! `LD_PRELOAD` as `/proc/self/fd/201`: nothing has to be installed beside the
//! binary, every package that ships the binary ships the object, and no file a
//! process of the same user could replace is ever loaded into the browser.
//! The descriptor is inherited across a wrapper script's `exec` (the Nix
//! `chromium` is a bash script that execs the real binary), so the final image
//! loads it too.
//!
//! [`process_is_non_dumpable`] tells whether another process is non-dumpable,
//! which the server checks before it drives a browser it started
//! ([`crate::browser::SurfaceBrowser::driver`]) and `ah desktop login-session`
//! checks while its surface browser runs.

/// The descriptor the preload object is placed on in the browser, named in
/// its `LD_PRELOAD` as `/proc/self/fd/201`. Away from 3 and 4 (the debugging
/// channel) and from the low numbers Chromium maps into its own children.
pub const PRELOAD_FD: i32 = 201;

/// The `LD_PRELOAD` entry that names the preload object in the browser.
pub const PRELOAD_PATH: &str = "/proc/self/fd/201";

/// The preload object, compiled by `build.rs` from `preload/nodump_preload.c`.
#[cfg(target_os = "linux")]
static PRELOAD_OBJECT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/libah_surface_nodump.so"));

/// Make this process non-dumpable and check that it is. Idempotent. A no-op
/// off Linux (see the issue the AQ10 milestone closed for the macOS and
/// Windows equivalents).
#[allow(unsafe_code)]
pub fn make_process_non_dumpable() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `prctl(PR_SET_DUMPABLE)` and `prctl(PR_GET_DUMPABLE)` take
        // only integer arguments and touch no memory of this process.
        unsafe {
            if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) != 0 {
                return Err(std::io::Error::other(
                    "the process is still dumpable after PR_SET_DUMPABLE 0",
                ));
            }
        }
    }
    Ok(())
}

/// Whether process `pid` is non-dumpable: `Some(true)` when it is,
/// `Some(false)` when it is not, `None` when it is gone.
///
/// Read as the kernel enforces it: `readlink(/proc/<pid>/exe)` needs
/// `PTRACE_MODE_READ` on the process, which a non-dumpable process refuses
/// (`EACCES`) to a caller without `CAP_SYS_PTRACE`. A caller that holds that
/// capability (root) reads every process and so sees `Some(false)`: a check
/// that cannot tell fails closed. This process is asked directly
/// (`PR_GET_DUMPABLE`). Always `Some(false)` off Linux.
#[allow(unsafe_code)]
pub fn process_is_non_dumpable(pid: u32) -> std::io::Result<Option<bool>> {
    #[cfg(target_os = "linux")]
    {
        if pid == std::process::id() {
            // SAFETY: as in `make_process_non_dumpable`.
            let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
            return Ok(Some(dumpable == 0));
        }
        match std::fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(_) => Ok(Some(false)),
            Err(error) if error.raw_os_error() == Some(libc::EACCES) => Ok(Some(true)),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Ok(Some(false))
    }
}

/// The pid of the process tracing process `pid` (0 when none), from the
/// `TracerPid:` line of `/proc/<pid>/status` (proc_pid_status(5)), which any
/// process may read, a non-dumpable one's too. `None` when `pid` is gone.
#[cfg(target_os = "linux")]
pub fn tracer_pid(pid: u32) -> std::io::Result<Option<u32>> {
    let status = match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(status) => status,
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("TracerPid:"))
        .and_then(|value| value.trim().parse().ok())
        .map(Some)
        .ok_or_else(|| std::io::Error::other(format!("/proc/{pid}/status has no TracerPid line")))
}

/// Confirm that the surface browser `pid` is out of reach of another process
/// of the user before the server trusts its debugging channel: non-dumpable
/// ([`process_is_non_dumpable`]), and traced by nobody.
///
/// The second check closes the race the preload leaves open: the browser is
/// dumpable from its `execve` until its preload constructor runs, and a
/// process that attached with `ptrace(2)` in that instant (where Yama allows
/// it) would stay attached after `PR_SET_DUMPABLE` 0. Once the browser is
/// non-dumpable no new attach can succeed, so non-dumpable and untraced, read
/// in that order, stays true. `Err` says why the browser is refused. Always
/// `Ok` off Linux.
pub fn confirm_surface_browser(pid: u32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        match process_is_non_dumpable(pid) {
            Ok(Some(true)) => {}
            Ok(Some(false)) => return Err(format!("process {pid} is dumpable")),
            Ok(None) => return Err(format!("process {pid} is gone")),
            Err(error) => return Err(format!("process {pid} cannot be checked: {error}")),
        }
        match tracer_pid(pid) {
            Ok(Some(0)) => Ok(()),
            Ok(Some(tracer)) => Err(format!("process {pid} is traced by process {tracer}")),
            Ok(None) => Err(format!("process {pid} is gone")),
            Err(error) => Err(format!("process {pid} cannot be checked: {error}")),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Ok(())
    }
}

/// The `LD_PRELOAD` of the browser: the preload object first, then whatever
/// the browser would have preloaded otherwise (`existing`), so a preload the
/// host relies on (a command-trace shim) keeps working. The loader accepts
/// `:` or spaces between entries (`ld.so(8)`).
pub fn chained_ld_preload(existing: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut value = std::ffi::OsString::from(PRELOAD_PATH);
    if let Some(existing) = existing.filter(|existing| !existing.is_empty()) {
        value.push(":");
        value.push(existing);
    }
    value
}

/// The sealed memfd holding the preload object, created once per process.
/// Close-on-exec: it reaches the browser only through the `dup2` onto
/// [`PRELOAD_FD`] in that one child's `pre_exec`.
#[cfg(target_os = "linux")]
pub(crate) fn preload_memfd() -> std::io::Result<std::os::fd::RawFd> {
    use std::os::fd::AsRawFd;
    static MEMFD: std::sync::OnceLock<Result<std::os::fd::OwnedFd, String>> =
        std::sync::OnceLock::new();
    match MEMFD.get_or_init(|| create_preload_memfd().map_err(|error| error.to_string())) {
        Ok(fd) => Ok(fd.as_raw_fd()),
        Err(error) => Err(std::io::Error::other(format!(
            "cannot prepare the surface browser's non-dumpable preload: {error}"
        ))),
    }
}

/// `MFD_EXEC` (Linux 6.3): an executable memfd where `vm.memfd_noexec` asks for
/// the flag. Older kernels refuse it with `EINVAL`, and need none.
#[cfg(target_os = "linux")]
const MFD_EXEC: libc::c_uint = 0x0010;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn create_preload_memfd() -> std::io::Result<std::os::fd::OwnedFd> {
    use std::io::Write as _;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let name = c"ah-surface-nodump";
    let base = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    let mut fd = unsafe { libc::memfd_create(name.as_ptr(), base | MFD_EXEC) };
    if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
        // SAFETY: as above.
        fd = unsafe { libc::memfd_create(name.as_ptr(), base) };
    }
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `memfd_create` returned a new descriptor that nothing else owns.
    let memfd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut file = std::fs::File::from(memfd);
    file.write_all(PRELOAD_OBJECT)?;
    // Nobody may change the object from now on, through this descriptor or
    // one opened through /proc.
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
    // SAFETY: `F_ADD_SEALS` takes an integer argument.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OwnedFd::from(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_preload_comes_first_and_an_existing_one_is_kept() {
        assert_eq!(chained_ld_preload(None), PRELOAD_PATH);
        assert_eq!(chained_ld_preload(Some("".as_ref())), PRELOAD_PATH);
        assert_eq!(
            chained_ld_preload(Some("/opt/shim.so other.so".as_ref())),
            format!("{PRELOAD_PATH}:/opt/shim.so other.so").as_str()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_preload_memfd_is_sealed_and_holds_the_object() {
        let fd = preload_memfd().expect("the memfd");
        // SAFETY: `F_GET_SEALS` takes no argument.
        #[allow(unsafe_code)]
        let seals = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
        assert!(seals & libc::F_SEAL_WRITE != 0, "write-sealed: {seals:#x}");
        assert!(seals & libc::F_SEAL_SEAL != 0, "seal-sealed: {seals:#x}");
        let bytes = std::fs::read(format!("/proc/self/fd/{fd}")).expect("read the object");
        assert_eq!(bytes, PRELOAD_OBJECT);
        assert_eq!(&bytes[..4], b"\x7fELF");
        // A write through a descriptor opened anew is refused too.
        let reopened = std::fs::OpenOptions::new().write(true).open(format!("/proc/self/fd/{fd}"));
        let refused = reopened.and_then(|mut file| {
            use std::io::Write as _;
            file.write_all(b"x")
        });
        assert!(refused.is_err(), "a sealed memfd refuses writes");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_becomes_non_dumpable_and_says_so() {
        make_process_non_dumpable().expect("non-dumpable");
        assert_eq!(
            process_is_non_dumpable(std::process::id()).unwrap(),
            Some(true)
        );
    }

    /// A dumpable process (a plain child) is refused, and so is a gone one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_dumpable_or_gone_browser_is_refused() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id();
        let refused = confirm_surface_browser(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert!(refused.unwrap_err().contains("dumpable"));
        assert!(confirm_surface_browser(u32::MAX - 1).unwrap_err().contains("gone"));
        assert_eq!(tracer_pid(std::process::id()).unwrap(), Some(0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_is_gone_is_neither() {
        // Pid numbers above the kernel's maximum (2^22) are never assigned.
        assert_eq!(process_is_non_dumpable(u32::MAX - 1).unwrap(), None);
    }
}
