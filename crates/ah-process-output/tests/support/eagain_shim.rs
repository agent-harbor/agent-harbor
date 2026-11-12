// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runs a test of this binary in a child process with `eagain_shim.c`
//! preloaded (agent-harbor #679): the child's first `poll(2)` or
//! `epoll_wait(2)` calls fail with EAGAIN, as they do on a host short of
//! memory. Linux only.

use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Set in the child: the parent's test is running it under the shim.
pub const CHILD: &str = "AH_EAGAIN_SHIM_CHILD";

/// The shim, compiled once per test binary with the C compiler of the
/// development environment.
fn shim() -> &'static PathBuf {
    static SHIM: OnceLock<PathBuf> = OnceLock::new();
    SHIM.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ah-eagain-shim");
        std::fs::create_dir_all(&dir).expect("shim directory");
        let source = dir.join("eagain_shim.c");
        std::fs::write(&source, include_str!("eagain_shim.c")).expect("shim source");
        let library = dir.join(format!("eagain_shim-{}.so", std::process::id()));
        let status = Command::new(std::env::var("CC").unwrap_or_else(|_| "cc".to_string()))
            .args(["-shared", "-fPIC", "-O1", "-o"])
            .arg(&library)
            .arg(&source)
            .arg("-ldl")
            .status()
            .expect("run the C compiler");
        assert!(
            status.success(),
            "compiling the EAGAIN shim failed: {status}"
        );
        library
    })
}

/// Run the test `name` of this binary in a child with the shim, its first
/// `poll` calls and first `epoll_wait` calls failing, and `env` set. A child
/// still running after a minute (a runtime whose workers died) is killed,
/// and fails the test.
pub fn run_child(name: &str, poll: u32, epoll: u32, env: &[(&str, &str)]) -> ExitStatus {
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("LD_PRELOAD", shim())
        .env("AH_FAULT_POLL_EAGAIN", poll.to_string())
        .env("AH_FAULT_EPOLL_EAGAIN", epoll.to_string());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("run the test binary under the shim");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("the child's status") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let status = child.wait().expect("the killed child's status");
            panic!("{name} hung under the EAGAIN shim and was killed ({status})");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether this process is a child [`run_child`] started.
pub fn in_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// In a child [`run_child`] started: make the next `count` thread starts
/// fail with EAGAIN.
#[allow(dead_code)] // not every test that includes this module uses it
pub fn fail_thread_starts(count: i64) {
    unsafe extern "C" {
        fn dlsym(
            handle: *mut std::ffi::c_void,
            symbol: *const std::ffi::c_char,
        ) -> *mut std::ffi::c_void;
    }
    // RTLD_DEFAULT: the global scope, where the preloaded shim is.
    let arm = unsafe {
        dlsym(
            std::ptr::null_mut(),
            c"ah_eagain_shim_fail_threads".as_ptr(),
        )
    };
    assert!(!arm.is_null(), "the EAGAIN shim is not loaded");
    let arm: extern "C" fn(std::ffi::c_long) = unsafe { std::mem::transmute(arm) };
    arm(count as std::ffi::c_long);
}
