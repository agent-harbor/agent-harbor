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
    #[cfg(target_os = "linux")]
    use ah_process_output::ReliableOutput as _;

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

    /// Run one binutils inspector (`readelf`, `nm`) from `PATH` on the
    /// embedded object and return its standard output. A missing tool fails
    /// the test: a skip would read as a pass.
    #[cfg(target_os = "linux")]
    fn inspect_preload_object(tool: &str, args: &[&str]) -> String {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("libah_surface_nodump.so");
        std::fs::write(&path, PRELOAD_OBJECT).expect("write the object out");
        let output = std::process::Command::new(tool)
            .args(args)
            .arg(&path)
            .reliable_output()
            .unwrap_or_else(|error| {
                panic!("cannot run `{tool}` (binutils, on PATH in the dev shell): {error}")
            });
        assert!(
            output.status.success(),
            "`{tool} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("UTF-8 output")
    }

    /// The preload needs nothing from any C library: no `DT_NEEDED` entry and
    /// no undefined dynamic symbol. That is what lets every toolchain the crate
    /// is built with (glibc, musl, the fully static musl one the release CLI
    /// uses) link it, and lets it load into a browser whatever C library that
    /// browser uses: an object linked against musl's libc would otherwise be
    /// preloaded into a glibc Chromium.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_preload_object_needs_nothing_from_any_libc() {
        let dynamic = inspect_preload_object("readelf", &["-W", "--dynamic"]);
        let needed: Vec<&str> = dynamic.lines().filter(|line| line.contains("(NEEDED)")).collect();
        assert!(needed.is_empty(), "the preload depends on {needed:?}");

        let undefined = inspect_preload_object("nm", &["--dynamic", "--undefined-only"]);
        let undefined: Vec<&str> =
            undefined.lines().filter(|line| !line.trim().is_empty()).collect();
        assert!(
            undefined.is_empty(),
            "the preload leaves symbols undefined: {undefined:?}"
        );

        // It still is a shared object with a constructor for ld.so to run.
        let sections =
            inspect_preload_object("readelf", &["-W", "--file-header", "--section-headers"]);
        assert!(sections.contains("DYN (Shared object file)"), "{sections}");
        assert!(
            sections.contains(".init_array"),
            "a constructor: {sections}"
        );
    }

    /// `sleep` from `PATH` (a dynamically linked glibc program in the dev
    /// shell) with the embedded preload on [`PRELOAD_FD`] and in `LD_PRELOAD`,
    /// as the surface browser gets it. When `refuse` is set, a seccomp filter
    /// installed in the child before `execve` answers `prctl(PR_SET_DUMPABLE)`
    /// with that `errno` (0: "success" without doing anything), the only way
    /// an unprivileged test can make the constructor's failure path run.
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    fn preloaded_sleep(seconds: &str, refuse: Option<i32>) -> std::process::Command {
        use std::os::unix::process::CommandExt as _;

        let memfd = preload_memfd().expect("the memfd");
        let mut command = std::process::Command::new("sleep");
        command.arg(seconds).env("LD_PRELOAD", PRELOAD_PATH);
        command.stderr(std::process::Stdio::piped());

        // `struct seccomp_data` (linux/seccomp.h): `nr` at 0, `arch` at 4,
        // `args[0]` at 16 (its low half on a little-endian machine).
        // AUDIT_ARCH_* from linux/audit.h.
        #[cfg(target_arch = "x86_64")]
        const AUDIT_ARCH: u32 = 0xc000_003e;
        #[cfg(target_arch = "aarch64")]
        const AUDIT_ARCH: u32 = 0xc000_00b7;
        let statement = |code: u32, k: u32| libc::sock_filter {
            code: code as u16,
            jt: 0,
            jf: 0,
            k,
        };
        let jump = |k: u32, jf: u8| libc::sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
            jt: 0,
            jf,
            k,
        };
        let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
        let errno = refuse.unwrap_or(0) as u32;
        // Every mismatch jumps to the last instruction, ALLOW.
        let filter = [
            statement(load, 4),
            jump(AUDIT_ARCH, 5),
            statement(load, 0),
            jump(libc::SYS_prctl as u32, 3),
            statement(load, 16),
            jump(libc::PR_SET_DUMPABLE as u32, 1),
            statement(
                libc::BPF_RET | libc::BPF_K,
                libc::SECCOMP_RET_ERRNO | (errno & 0xffff),
            ),
            statement(libc::BPF_RET | libc::BPF_K, libc::SECCOMP_RET_ALLOW),
        ];
        let install_filter = refuse.is_some();
        // SAFETY: the closure runs in the forked child before `execve` and
        // calls only async-signal-safe system calls; `filter` is moved into it
        // and outlives the `seccomp` call that copies it into the kernel.
        unsafe {
            command.pre_exec(move || {
                if libc::dup2(memfd, PRELOAD_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if install_filter {
                    let program = libc::sock_fprog {
                        len: filter.len() as u16,
                        filter: filter.as_ptr().cast_mut(),
                    };
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                        || libc::syscall(
                            libc::SYS_seccomp,
                            libc::SECCOMP_SET_MODE_FILTER,
                            0,
                            &program as *const libc::sock_fprog,
                        ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        command
    }

    /// The real property, in a dynamically linked glibc process as the
    /// surface browser is: once the preload's constructor has run, the process
    /// is non-dumpable, so its `/proc/<pid>/exe` is refused to this process.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_glibc_process_preloaded_with_the_object_is_non_dumpable() {
        let mut child = preloaded_sleep("30", None).spawn().expect("spawn sleep");
        let pid = child.id();
        let mut state = None;
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            state = process_is_non_dumpable(pid).unwrap();
            // Only a reading taken after `execve` counts: the forked child is
            // non-dumpable before it if this test process already is (another
            // test makes it so). `/proc/<pid>/cmdline` stays readable and
            // names `sleep` once the new image (and so the constructor that
            // runs before its `main`) is in place.
            let image = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            if image.windows(5).any(|window| window == b"sleep") && state == Some(true) {
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(state, Some(true), "the preloaded sleep is non-dumpable");
    }

    /// The constructor fails closed, on both of its checks: when
    /// `PR_SET_DUMPABLE` 0 fails (`EPERM`), and when it "succeeds" without
    /// effect (the process still reads as dumpable). Either way the process
    /// exits 125 before `main`, with the APR-AREQ6 message on stderr.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_cannot_become_non_dumpable_exits_125_with_the_message() {
        const MESSAGE: &str = "ah-surface-nodump: cannot make this process non-dumpable \
                               (APR-AREQ6); refusing to run\n";
        for refuse in [libc::EPERM, 0] {
            let output = preloaded_sleep("0", Some(refuse)).reliable_output().expect("run sleep");
            assert_eq!(
                output.status.code(),
                Some(125),
                "errno {refuse}: {output:?}"
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                MESSAGE,
                "errno {refuse}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_is_gone_is_neither() {
        // Pid numbers above the kernel's maximum (2^22) are never assigned.
        assert_eq!(process_is_non_dumpable(u32::MAX - 1).unwrap(), None);
    }
}
