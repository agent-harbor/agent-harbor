// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reaper executable of this crate's unit tests: the unit-test binary
//! itself, so `cargo test --lib` / `cargo nextest run --lib` need no other
//! binary.
//!
//! A unit-test binary's `main` belongs to `libtest`, so it cannot call
//! [`crate::reaper::main_if_requested`] first thing in `main`. This module
//! instead registers a function that the loader runs *before* `main` — an ELF
//! `.init_array` entry on Linux, a Mach-O `__mod_init_func` entry on macOS,
//! which is what a C `__attribute__((constructor))` emits. It reads the
//! process's own arguments from the kernel (`/proc/self/cmdline`; on macOS
//! `_NSGetArgv`), not from `std`, whose argument capture may not have run yet,
//! and when `argv[1]` is [`crate::reaper::REAPER_ARGUMENT`] it serves as a
//! reaper and never returns — before any thread exists, exactly as an
//! executable whose `main` calls the hook first. In every other run
//! (`--list`, `--exact …`) it returns at once and `libtest` runs as usual.
//!
//! It deliberately does not *install* the hook: to the unit tests this binary
//! is still an executable without it (`ReaperExecutable::CurrentExe` fails
//! with `ReaperHookMissing`, which a test asserts). The integration tests use
//! the crate's fixture binary, whose `main` calls the real hook.
//!
//! A second role, [`HOLD_ARGUMENT`], makes the binary a process that holds
//! memory (so it takes a while to exit once killed) for the kill tests; a
//! third (Linux), [`NODUMP_ARGUMENT`], a non-dumpable `setsid()` escapee that
//! a `hidepid` `/proc` hides from a viewer without `CAP_SYS_PTRACE`.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use crate::process::{HostOptions, ReaperExecutable};

/// `argv[1]` that makes this binary hold memory and idle:
/// `<exe> --ah-plugin-host-unit-hold <beat-file> <MiB>` touches `MiB` MiB,
/// then writes its PID to `beat-file` and sleeps until killed.
pub(crate) const HOLD_ARGUMENT: &str = "--ah-plugin-host-unit-hold";

/// `argv[1]` that makes this binary a hidden escapee (Linux):
/// `<exe> --ah-plugin-host-unit-nodump <pid-file>` leaves its session
/// (`setsid`), makes itself non-dumpable (`prctl(PR_SET_DUMPABLE, 0)`, as
/// `ssh-agent` does), then writes its PID to `pid-file` (only once both
/// succeeded; it exits otherwise) and sleeps until killed. A `/proc` mounted
/// `hidepid` then hides it from every viewer without `CAP_SYS_PTRACE` — of its
/// own uid too (the kernel's `ptrace_may_access` dumpable check).
#[cfg(target_os = "linux")]
pub(crate) const NODUMP_ARGUMENT: &str = "--ah-plugin-host-unit-nodump";

/// The function the loader runs before `main` (see the module docs). Linux
/// and macOS are the unix targets this crate supports, each with its own
/// initializer section; Windows has no reaper (`lib.rs` compiles this module
/// only on unix).
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
static BEFORE_MAIN: extern "C" fn() = before_main;

extern "C" fn before_main() {
    let arguments = own_arguments();
    match arguments.get(1).map(Vec::as_slice) {
        Some(first) if first == crate::reaper::REAPER_ARGUMENT.as_bytes() => {
            crate::process::serve_as_reaper()
        }
        Some(first) if first == HOLD_ARGUMENT.as_bytes() => hold(&arguments),
        #[cfg(target_os = "linux")]
        Some(first) if first == NODUMP_ARGUMENT.as_bytes() => nodump(&arguments),
        _ => {}
    }
}

/// [`NODUMP_ARGUMENT`]: leave the session, become non-dumpable, report,
/// idle until killed.
#[cfg(target_os = "linux")]
fn nodump(arguments: &[Vec<u8>]) -> ! {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: plain syscalls on this process alone.
    let ready =
        unsafe { libc::setsid() > 0 && libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0 };
    if !ready {
        // SAFETY: plain syscall; no pid file means the test fails loudly.
        unsafe { libc::_exit(1) };
    }
    if let Some(file) = arguments.get(2) {
        let file = std::path::Path::new(OsStr::from_bytes(file));
        // Written aside and renamed, so a reader never sees a partial PID.
        let aside = file.with_extension("tmp");
        if std::fs::write(&aside, std::process::id().to_string()).is_err()
            || std::fs::rename(&aside, file).is_err()
        {
            // SAFETY: plain syscall.
            unsafe { libc::_exit(1) };
        }
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// This process's arguments, from the kernel's record of them.
#[cfg(target_os = "linux")]
fn own_arguments() -> Vec<Vec<u8>> {
    let Ok(cmdline) = std::fs::read("/proc/self/cmdline") else {
        return Vec::new();
    };
    cmdline.split(|byte| *byte == 0).map(<[u8]>::to_vec).collect()
}

/// This process's arguments, from the C runtime's record of them.
#[cfg(target_os = "macos")]
fn own_arguments() -> Vec<Vec<u8>> {
    // SAFETY: `_NSGetArgc` / `_NSGetArgv` point at the process's argument
    // count and vector, set up by the loader before any initializer runs;
    // each argument is a NUL-terminated string.
    unsafe {
        let count = usize::try_from(*libc::_NSGetArgc()).unwrap_or(0);
        let vector = *libc::_NSGetArgv();
        (0..count)
            .map(|index| std::ffi::CStr::from_ptr(*vector.add(index)).to_bytes().to_vec())
            .collect()
    }
}

/// [`HOLD_ARGUMENT`]: touch the memory, report, idle until killed.
fn hold(arguments: &[Vec<u8>]) -> ! {
    use std::os::unix::ffi::OsStrExt;
    let mib = arguments
        .get(3)
        .and_then(|value| std::str::from_utf8(value).ok()?.parse::<usize>().ok())
        .unwrap_or(0);
    let held = vec![1u8; mib << 20];
    std::hint::black_box(&held);
    if let Some(beat) = arguments.get(2) {
        let _ = std::fs::write(OsStr::from_bytes(beat), std::process::id().to_string());
    }
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// The reaper executable of the unit tests: this binary.
pub(crate) fn reaper_executable() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

/// Launch options whose reaper is this binary.
pub(crate) fn options() -> Result<HostOptions, String> {
    Ok(HostOptions {
        reaper: ReaperExecutable::Path(reaper_executable()?),
        ..HostOptions::default()
    })
}

/// The name libtest gives unit test `name` of module `module` (its
/// `module_path!()`): the module path without the crate name.
fn test_path(module: &str, name: &str) -> String {
    let path = module.split_once("::").map_or(module, |(_, rest)| rest);
    format!("{path}::{name}")
}

/// `Ok` when `output`, a [`rerun`] of test `name` of module `module`, shows
/// that exactly that test ran and passed and nothing else did
/// ([`crate::test_log::exactly_one_passed`]). The exit status alone cannot
/// say so: libtest also exits successfully when `--exact` selects nothing.
pub(crate) fn ran_exactly_once(output: &str, module: &str, name: &str) -> Result<(), String> {
    crate::test_log::exactly_one_passed(output, &test_path(module, name))
}

/// Run the unit test `name` of module `module` (its `module_path!()`) again,
/// alone, in a child process of this binary with `env` added: for tests that
/// must change process-wide state (resource limits, signal dispositions) or
/// run inside namespaces, which must not leak into other tests sharing this
/// process. Waits at most `timeout` (then kills it: status `None`) and
/// returns the exit status and everything the child printed; judge the
/// output with [`ran_exactly_once`] as well as the status.
pub(crate) fn rerun(
    module: &str,
    name: &str,
    env: &[(&str, &OsStr)],
    timeout: Duration,
) -> Result<(Option<ExitStatus>, String), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let test = test_path(module, name);
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let output = scratch.path().join("output");
    let file = std::fs::File::create(&output).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(exe);
    command
        .args([test.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|e| format!("rerun {test}: {e}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            // This test's own child.
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = std::fs::read_to_string(&output).unwrap_or_default();
    Ok((status, text))
}
