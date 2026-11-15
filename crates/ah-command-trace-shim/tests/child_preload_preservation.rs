// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim propagates itself into a child without dropping the other
//! libraries the parent asked the child to preload.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "Runtime Modes (single
//! shim)". Issue:
//! `issues/2026-11-04-the-command-trace-shim-replaces-a-childs-ld-preload-dropping-every-other-preloaded-library.org`.
//!
//! A program under the shim that starts a child with
//! `LD_PRELOAD=<lib>:<shim>` (a filesystem monitor, a sanitizer runtime, rr's
//! preload library) used to give it `LD_PRELOAD=<shim>` alone: the
//! propagation hooks replaced the variable with the list of libraries that
//! propagate.
//!
//! Each case runs **this test binary** under the shim with a recorder
//! listening. The helper is a constructor (below), so it runs before
//! libtest's `main`: it starts this binary again, with `execve` or
//! `posix_spawn`, giving it the `LD_PRELOAD` value the case names (or none).
//! That child, also a constructor, reports the `LD_PRELOAD` the kernel gave
//! it (`/proc/self/environ`, which nothing in the process can rewrite) and
//! the entries of it its loader did not map. The test checks both.

#![cfg(target_os = "linux")]

use std::ffi::{CString, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_server::test_utils::TestServer;

/// Selects the helper: `execve` or `posix_spawn` (the parent), `report`
/// (the child).
const HELPER_ENV: &str = "AH_TEST_CHILD_PRELOAD_HELPER";
/// The `LD_PRELOAD` the parent gives the child; unset: the child's
/// environment has no `LD_PRELOAD`.
const CHILD_PRELOAD_ENV: &str = "AH_TEST_CHILD_PRELOAD_VALUE";
/// Where the child writes its report.
const REPORT_ENV: &str = "AH_TEST_CHILD_PRELOAD_REPORT";
/// When set, the parent puts the opt-out marker into the child's environment.
const CHILD_OPT_OUT_ENV: &str = "AH_TEST_CHILD_OPT_OUT";
/// The marker: a child whose environment carries it is started outside the
/// shim (`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION`, the variable that already
/// turns propagation off in a process that carries it). It is spelled out
/// here: linking `stackable-hooks` into this binary would give the helper a
/// second copy of the hooks beside the shim's, and they recurse into each
/// other. The shim crate's unit test
/// `the_disable_variable_is_the_hooks_leave_marker` ties the name to the
/// constant the hooks read.
const OPT_OUT_MARKER: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";

/// What the child reports for an environment without `LD_PRELOAD`.
const UNSET: &str = "<unset>";

/// Exit codes for a failed precondition, so a broken helper is not mistaken
/// for the shim's doing.
const EXIT_BAD_ENV: i32 = 92;
const EXIT_SETUP_FAILED: i32 = 93;

const CASE_LIMIT: Duration = Duration::from_secs(30);

#[ctor::ctor]
fn child_preload_helper() {
    let Some(mode) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = match mode.to_str() {
        Some("report") => helper::report(),
        Some(mode) => helper::start_child(mode),
        None => EXIT_BAD_ENV,
    };
    // SAFETY: ends the helper process through the hooked libc `exit`, as a
    // real program would.
    unsafe { libc::exit(code) };
}

mod helper {
    use super::*;

    /// The child: write its `LD_PRELOAD` as the kernel passed it, and on a
    /// second line the entries of it that are not mapped into the process.
    pub(super) fn report() -> i32 {
        let Some(report) = std::env::var_os(REPORT_ENV) else {
            return EXIT_BAD_ENV;
        };
        let Ok(environ) = std::fs::read("/proc/self/environ") else {
            return EXIT_SETUP_FAILED;
        };
        let preload = environ
            .split(|byte| *byte == 0)
            .find_map(|entry| entry.strip_prefix(b"LD_PRELOAD="))
            .map(|value| String::from_utf8_lossy(value).into_owned());
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        let mapped: Vec<PathBuf> = maps
            .lines()
            .filter_map(|line| line.split_whitespace().nth(5))
            .filter(|path| path.starts_with('/'))
            .filter_map(|path| std::fs::canonicalize(path).ok())
            .collect();
        let unmapped: Vec<&str> = preload
            .as_deref()
            .unwrap_or_default()
            .split([':', ' '])
            .filter(|entry| !entry.is_empty())
            .filter(|entry| {
                !std::fs::canonicalize(entry).is_ok_and(|entry| mapped.contains(&entry))
            })
            .collect();
        let text = format!(
            "{}\n{}\n",
            preload.as_deref().unwrap_or(UNSET),
            unmapped.join(":")
        );
        if std::fs::write(report, text).is_err() {
            return EXIT_SETUP_FAILED;
        }
        0
    }

    /// The parent: start this binary as the reporting child, with `mode`
    /// (`execve` or `posix_spawn`) and the environment it inherited, except
    /// that `LD_PRELOAD` is `CHILD_PRELOAD_ENV`'s value, or absent.
    pub(super) fn start_child(mode: &str) -> i32 {
        let Ok(exe) = std::env::current_exe() else {
            return EXIT_SETUP_FAILED;
        };
        let preload = std::env::var_os(CHILD_PRELOAD_ENV);
        let mut env: Vec<CString> = std::env::vars_os()
            .filter(|(key, _)| key != "LD_PRELOAD" && key != HELPER_ENV && key != CHILD_OPT_OUT_ENV)
            .map(|(key, value)| entry(key, value))
            .collect();
        env.push(entry(HELPER_ENV.into(), "report".into()));
        if std::env::var_os(CHILD_OPT_OUT_ENV).is_some() {
            env.push(entry(OPT_OUT_MARKER.into(), "1".into()));
        }
        if let Some(preload) = preload {
            env.push(entry("LD_PRELOAD".into(), preload));
        }
        let Ok(path) = CString::new(exe.as_os_str().as_bytes()) else {
            return EXIT_SETUP_FAILED;
        };
        let argv = [path.as_ptr(), std::ptr::null()];
        let mut envp: Vec<*const libc::c_char> = env.iter().map(|e| e.as_ptr()).collect();
        envp.push(std::ptr::null());

        // SAFETY: `path`, `argv` and `envp` are NUL-terminated and outlive the
        // calls; `execve` and `posix_spawn` resolve to the shim's hooks.
        unsafe {
            match mode {
                "execve" => {
                    libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                    EXIT_SETUP_FAILED
                }
                "posix_spawn" => {
                    let mut pid: libc::pid_t = 0;
                    let rc = libc::posix_spawn(
                        &mut pid,
                        path.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        argv.as_ptr() as *const *mut libc::c_char,
                        envp.as_ptr() as *const *mut libc::c_char,
                    );
                    if rc != 0 {
                        return EXIT_SETUP_FAILED;
                    }
                    let mut status = 0;
                    if libc::waitpid(pid, &mut status, 0) != pid || !libc::WIFEXITED(status) {
                        return EXIT_SETUP_FAILED;
                    }
                    libc::WEXITSTATUS(status)
                }
                _ => EXIT_BAD_ENV,
            }
        }
    }

    fn entry(key: OsString, value: OsString) -> CString {
        let mut bytes = key.into_vec();
        bytes.push(b'=');
        bytes.extend(value.into_vec());
        CString::new(bytes).expect("environment entries have no NUL")
    }
}

/// What the child reported.
struct Report {
    preload: String,
    unmapped: String,
}

/// Run the parent helper under the shim with a live recorder; it starts the
/// child with `mode`, passing it `LD_PRELOAD=<child_preload>` (or none).
fn run_case(mode: &str, child_preload: Option<&str>) -> Report {
    run_case_with(mode, child_preload, false)
}

/// As [`run_case`]; `opt_out`: the parent marks the child as leaving the
/// session ([`OPT_OUT_MARKER`] in the child's environment).
fn run_case_with(mode: &str, child_preload: Option<&str>, opt_out: bool) -> Report {
    let shim = shim();
    let dir = tempfile::Builder::new().prefix("preload").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("isolated home");
    let report = dir.path().join("report");

    let server = TestServer::new(&socket);
    let serving = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        let _ = runtime.block_on(serving.run());
    });
    wait_for_socket(&socket);

    let stderr_path = dir.path().join("stderr");
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .env_clear()
        .env(HELPER_ENV, mode)
        .env(REPORT_ENV, &report)
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("LD_PRELOAD", &shim)
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
    if let Some(value) = child_preload {
        command.env(CHILD_PRELOAD_ENV, value);
    }
    if opt_out {
        command.env(CHILD_OPT_OUT_ENV, "1");
    }
    let mut child = command.spawn().expect("spawn the helper under the shim");
    let deadline = Instant::now() + CASE_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{mode}: the helper did not finish in {CASE_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    assert_eq!(
        status.code(),
        Some(0),
        "{mode}: the helper failed (92: bad environment, 93: setup)\n    stderr: {}",
        stderr.trim()
    );
    let text = std::fs::read_to_string(&report).expect("the child's report");
    let mut lines = text.lines();
    Report {
        preload: lines.next().unwrap_or_default().to_string(),
        unmapped: lines.next().unwrap_or_default().to_string(),
    }
}

/// The shim under test: `AH_CMDTRACE_SHIM` (the nextest setup script's), or
/// the one built next to this test.
fn shim() -> String {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    shim.display().to_string()
}

/// Two libraries for the parent to preload, other than the shim: the C
/// library this test runs with and its `libm`, which the C library ships
/// beside it.
fn other_libraries() -> (String, String) {
    let maps = std::fs::read_to_string("/proc/self/maps").expect("/proc/self/maps");
    let libc = maps
        .lines()
        .filter_map(|line| line.split_whitespace().nth(5))
        .find(|path| path.ends_with("/libc.so.6"))
        .expect("libc.so.6 mapped into this test");
    let libm = Path::new(libc).with_file_name("libm.so.6");
    assert!(libm.is_file(), "no libm beside {libc}");
    (libm.display().to_string(), libc.to_string())
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn assert_child_preload(mode: &str, child_preload: Option<&str>, expected: &str) {
    let report = run_case(mode, child_preload);
    assert_eq!(
        report.preload, expected,
        "{mode}: the child started with LD_PRELOAD={child_preload:?} must keep every \
         library its parent named, in order, and have the shim"
    );
    assert!(
        report.unmapped.is_empty(),
        "{mode}: the child's loader did not map {}",
        report.unmapped
    );
}

/// `execve` with `LD_PRELOAD=<libm>:<libc>`: the child keeps both and gets
/// the shim after them.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn execve_keeps_the_childs_preloads_and_adds_the_shim() {
    let (libm, libc) = other_libraries();
    let shim = shim();
    assert_child_preload(
        "execve",
        Some(&format!("{libm}:{libc}")),
        &format!("{libm}:{libc}:{shim}"),
    );
}

/// `execve` with the shim already named between two other libraries: the
/// value reaches the child unchanged.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn execve_leaves_a_preload_that_names_the_shim_unchanged() {
    let (libm, libc) = other_libraries();
    let shim = shim();
    let value = format!("{libm}:{shim}:{libc}");
    assert_child_preload("execve", Some(&value), &value);
}

/// `posix_spawn` with `LD_PRELOAD=<libm>:<shim>`, the issue's case: the
/// child arrived with the shim alone.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn posix_spawn_keeps_the_childs_preloads() {
    let (libm, _) = other_libraries();
    let shim = shim();
    let value = format!("{libm}:{shim}");
    assert_child_preload("posix_spawn", Some(&value), &value);
}

/// `posix_spawn` with `LD_PRELOAD=<libm>:<libc>`: the shim is added after
/// them.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn posix_spawn_adds_the_shim_after_the_childs_preloads() {
    let (libm, libc) = other_libraries();
    let shim = shim();
    assert_child_preload(
        "posix_spawn",
        Some(&format!("{libm}:{libc}")),
        &format!("{libm}:{libc}:{shim}"),
    );
}

/// A child started with no `LD_PRELOAD` still gets the shim: propagation to
/// indirect children is the capture-only mode's guarantee (the spec's
/// "Runtime Modes"), and nothing else is added.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn execve_without_a_preload_still_propagates_the_shim_alone() {
    let shim = shim();
    assert_child_preload("execve", None, &shim);
}

/// A child whose environment carries the opt-out marker runs without the shim,
/// by any launch call, and keeps every other library its parent preloaded.
/// Without it the shim is added (the cases above).
///
/// Issue: `issues/2026-11-08-the-command-trace-shim-follows-a-process-started-without-the-session-environment.org`.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_marked_child_gets_no_shim_and_keeps_its_other_preloads() {
    let (libm, libc) = other_libraries();
    let shim = shim();
    for mode in ["execve", "posix_spawn"] {
        // The shim among other libraries: it alone is removed.
        let report = run_case_with(mode, Some(&format!("{libm}:{shim}:{libc}")), true);
        assert_eq!(
            report.preload,
            format!("{libm}:{libc}"),
            "{mode}: shim named"
        );
        assert!(
            report.unmapped.is_empty(),
            "{mode}: unmapped {}",
            report.unmapped
        );
        // Other libraries only: not changed, and the shim is not added.
        let report = run_case_with(mode, Some(&format!("{libm}:{libc}")), true);
        assert_eq!(
            report.preload,
            format!("{libm}:{libc}"),
            "{mode}: no shim named"
        );
        // The shim alone: the variable goes.
        let report = run_case_with(mode, Some(&shim), true);
        assert_eq!(report.preload, UNSET, "{mode}: shim alone");
        // Nothing preloaded: the shim is not added.
        let report = run_case_with(mode, None, true);
        assert_eq!(report.preload, UNSET, "{mode}: no preload");
    }
}
