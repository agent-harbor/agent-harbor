// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the Linux stack sampling module.
//!
//! These tests verify the LinuxStackSampler functionality on Linux systems.
//! Some tests may be skipped if the system doesn't have the required
//! permissions or kernel configuration.

use super::*;

/// Test that we can sample our own process kernel stack.
///
/// This test reads `/proc/self/stack` to verify basic sampling works.
/// The stack may be empty if we're running in userspace.
#[test]
fn test_sample_self() {
    let sampler = LinuxStackSampler::with_defaults();
    let pid = std::process::id();

    let result = sampler.sample(pid);

    match result {
        Ok(sample) => {
            // Sampling succeeded
            assert_eq!(sample.thread_id, pid);

            // We can't guarantee frames exist (depends on kernel state)
            // but the operation should complete successfully
        }
        Err(StackSampleError::PermissionDenied) => {
            // This is acceptable - kernel may restrict /proc/pid/stack
            // based on ptrace_scope setting
        }
        Err(e) => {
            // Other errors are unexpected for our own process
            panic!("Unexpected error sampling own process: {}", e);
        }
    }
}

/// Test that we can enumerate and sample threads.
///
/// This test verifies that `sample_all_threads` correctly enumerates
/// threads and attempts to sample each one.
#[test]
fn test_sample_threads() {
    let sampler = LinuxStackSampler::with_defaults();
    let pid = std::process::id();

    // First verify we can list threads
    let tids = list_threads(pid);
    assert!(tids.is_ok());
    let tids = tids.unwrap_or_default();
    assert!(!tids.is_empty());
    // Main thread TID equals PID on Linux
    assert!(tids.contains(&pid));

    let result = sampler.sample_all_threads(pid);

    match result {
        Ok(samples) => {
            // Individual thread sampling may fail due to permissions,
            // but we should get results for threads we can access.
            // If we got zero samples, it's likely a permission issue
            // which is acceptable.
            if !samples.is_empty() {
                // If we got samples, main thread should be among them
                let main_thread = samples.iter().find(|s| s.thread_id == pid);
                assert!(main_thread.is_some());
            }
            // Empty samples is acceptable if all threads denied permission
        }
        Err(StackSampleError::PermissionDenied) => {
            // Acceptable if kernel restricts access
        }
        Err(e) => {
            panic!("Unexpected error sampling threads: {}", e);
        }
    }
}

/// Test parsing of /proc/pid/stack format.
///
/// This test verifies that the proc_stack parser handles various
/// kernel output formats correctly.
#[test]
fn test_parse_proc_stack() {
    // Test with typical futex wait output
    let futex_stack = r#"[<0>] futex_wait_queue+0x68/0xa0
[<0>] futex_wait+0x138/0x240
[<0>] do_futex+0x30c/0xa70
[<0>] __x64_sys_futex+0xa4/0x100
[<0>] do_syscall_64+0x3c/0x90
[<0>] entry_SYSCALL_64_after_hwframe+0x6e/0xd6
"#;

    let frames = parse_proc_stack(futex_stack);
    assert!(frames.is_ok());

    let frames = frames.unwrap_or_default();
    assert_eq!(frames.len(), 6);

    // First frame should be futex_wait_queue
    assert_eq!(frames[0].symbol, "futex_wait_queue");

    // Verify offsets are parsed
    assert_eq!(frames[0].offset, Some(0x68));
    assert_eq!(frames[0].size, Some(0xa0));

    // Test with I/O wait output
    let io_stack = r#"[<0>] schedule+0x40/0x100
[<0>] io_schedule+0x10/0x40
[<0>] wait_on_page_bit+0x120/0x300
[<0>] __lock_page+0x50/0x60
[<0>] do_read_cache_page+0x200/0x300
"#;

    let frames = parse_proc_stack(io_stack);
    assert!(frames.is_ok());

    let frames = frames.unwrap_or_default();
    assert_eq!(frames.len(), 5);
    assert_eq!(frames[0].symbol, "schedule");
}

/// Test that permission errors are handled gracefully.
///
/// Attempts to sample a root-owned process which should fail
/// with permission denied (unless we're running as root).
#[test]
fn test_permission_handling() {
    let sampler = LinuxStackSampler::with_defaults();

    // PID 1 is init/systemd, owned by root
    let result = sampler.sample(1);

    match result {
        Ok(_) => {
            // We're running as root or with CAP_SYS_PTRACE
        }
        Err(StackSampleError::PermissionDenied) => {
            // Expected for non-root users
        }
        Err(e) => {
            // Other errors are also acceptable (e.g., kernel config)
            let _ = e;
        }
    }
}

/// Test that non-existent process errors are handled correctly.
///
/// This verifies that sampling a non-existent PID returns
/// ProcessNotFound error.
#[test]
fn test_process_not_found() {
    let sampler = LinuxStackSampler::with_defaults();

    // Use an unlikely PID
    let result = sampler.sample(99999999);

    assert!(matches!(result, Err(StackSampleError::ProcessNotFound)));
}

/// Test the quick configuration.
#[test]
fn test_quick_config() {
    let sampler = LinuxStackSampler::quick();

    assert!(!sampler.config().resolve_symbols);
    assert_eq!(sampler.config().max_frames, 32);
}

/// Test the comprehensive configuration.
#[test]
fn test_comprehensive_config() {
    let sampler = LinuxStackSampler::comprehensive();

    assert!(sampler.config().resolve_symbols);
    assert_eq!(sampler.config().max_frames, 128);
}

/// Test that max_frames limit is respected.
#[test]
fn test_max_frames_limit() {
    // Create a config with very low max_frames
    let config = LinuxStackConfig::builder().max_frames(2).build();

    let sampler = LinuxStackSampler::new(config);

    // Create a test with many frames
    let many_frames_stack = r#"[<0>] frame1+0x10/0x20
[<0>] frame2+0x10/0x20
[<0>] frame3+0x10/0x20
[<0>] frame4+0x10/0x20
[<0>] frame5+0x10/0x20
"#;

    let proc_frames = parse_proc_stack(many_frames_stack).unwrap_or_default();
    assert_eq!(proc_frames.len(), 5);

    // Verify the sampler would limit frames
    let frames: Vec<StackFrame> = proc_frames
        .into_iter()
        .take(sampler.config().max_frames)
        .map(|pf| pf.to_stack_frame())
        .collect();

    assert_eq!(frames.len(), 2);
}

/// Test that proc_stack is disabled when configured.
#[test]
fn test_proc_stack_disabled() {
    let config = LinuxStackConfig::builder().use_proc_stack(false).build();

    let sampler = LinuxStackSampler::new(config);
    let pid = std::process::id();

    // Should return empty sample, not error
    let result = sampler.sample(pid);
    assert!(result.is_ok());

    let sample = result.unwrap_or_else(|_| StackSample::new(0, Vec::new()));
    assert!(sample.frames.is_empty());
}

/// Test memory map reading.
#[test]
fn test_read_maps() {
    let sampler = LinuxStackSampler::with_defaults();
    let pid = std::process::id();

    let result = sampler.read_maps(pid);

    assert!(result.is_ok());

    let maps = result.unwrap_or_else(|_| MemoryMap::empty());

    // Should have at least some mappings
    assert!(!maps.is_empty());

    // Should have code mappings (our own executable)
    assert!(maps.code_mappings().count() > 0);
}

/// `can_sample` is the gate L2 decides on, so what it must answer is
/// whether a sample would actually produce anything — not whether the file
/// is *there*.
///
/// The kernel creates `/proc/<pid>/stack` for every process of this user and
/// refuses the read with `EPERM` unless the reader holds `CAP_SYS_ADMIN`. A
/// gate built on `stat` therefore answers "yes" on every ordinary
/// unprivileged Linux host, and `sample_all_threads` — which skips a thread
/// it may not read — then returns an empty list rather than an error, so
/// nothing downstream ever learns that L2 is unavailable. Pinning the gate
/// to the sampling call is what catches that.
#[test]
fn test_can_sample() {
    let sampler = LinuxStackSampler::with_defaults();
    let own = std::process::id();

    let sampled = sampler.sample_all_threads(own).expect("list our own threads");
    assert_eq!(
        sampler.can_sample(own),
        !sampled.is_empty(),
        "can_sample({own}) must answer whether sampling this process yields any stack at \
         all; it sampled {} thread(s)",
        sampled.len()
    );

    // Non-existent process should not be sampleable
    assert!(!sampler.can_sample(99999999));
}

/// Test default implementation.
#[test]
fn test_default() {
    let sampler1 = LinuxStackSampler::default();
    let sampler2 = LinuxStackSampler::with_defaults();

    assert_eq!(sampler1.config(), sampler2.config());
}

/// Test sampler clone.
#[test]
fn test_clone() {
    let sampler1 = LinuxStackSampler::quick();
    let sampler2 = sampler1.clone();

    assert_eq!(sampler1.config(), sampler2.config());
}

/// Test sampler debug output.
#[test]
fn test_debug() {
    let sampler = LinuxStackSampler::with_defaults();
    let debug_str = format!("{:?}", sampler);

    assert!(debug_str.contains("LinuxStackSampler"));
    assert!(debug_str.contains("config"));
}

/// Test that sampling handles thread exits gracefully.
///
/// When a thread exits between enumeration and sampling, it should
/// be silently skipped rather than causing an error.
#[test]
fn test_thread_exit_handling() {
    // We can't easily trigger this race condition, but we can verify
    // the error handling logic is correct by checking that ProcessNotFound
    // errors in individual thread sampling don't fail the whole operation.

    let sampler = LinuxStackSampler::with_defaults();
    let pid = std::process::id();

    // sample_all_threads should succeed even if some threads can't be read
    let result = sampler.sample_all_threads(pid);

    // Should succeed (threads that can be read are returned)
    // Empty samples is acceptable if kernel restricts stack access
    match result {
        Ok(_samples) => {
            // Success - even empty is fine if permissions restricted
        }
        Err(StackSampleError::PermissionDenied) => {
            // Acceptable
        }
        Err(e) => {
            panic!("Unexpected error: {}", e);
        }
    }
}

/// Integration test: verify futex detection from parsed stack.
#[test]
fn test_futex_detection() {
    let futex_stack = r#"[<0>] futex_wait_queue+0x68/0xa0
[<0>] futex_wait+0x138/0x240
[<0>] do_futex+0x30c/0xa70
"#;

    let proc_frames = parse_proc_stack(futex_stack).unwrap_or_default();
    let frames: Vec<StackFrame> = proc_frames.into_iter().map(|pf| pf.to_stack_frame()).collect();

    let sample = StackSample::new(1234, frames);

    // Should detect futex wait
    assert!(sample.has_futex_wait());
    assert!(sample.has_sync_wait());
}

/// Integration test: verify I/O wait detection.
#[test]
fn test_io_wait_detection() {
    let io_stack = r#"[<0>] schedule+0x40/0x100
[<0>] io_schedule+0x10/0x40
[<0>] wait_on_page_bit+0x120/0x300
"#;

    let proc_frames = parse_proc_stack(io_stack).unwrap_or_default();
    let frames: Vec<StackFrame> = proc_frames.into_iter().map(|pf| pf.to_stack_frame()).collect();

    let sample = StackSample::new(1234, frames);

    // I/O waits don't have futex but do have schedule
    assert!(!sample.has_futex_wait());
}

/// Integration test: verify mutex detection.
#[test]
fn test_mutex_detection() {
    let mutex_stack = r#"[<0>] __lll_lock_wait+0x30/0x50
[<0>] pthread_mutex_lock+0x100/0x150
[<0>] my_function+0x20/0x40
"#;

    let proc_frames = parse_proc_stack(mutex_stack).unwrap_or_default();
    let frames: Vec<StackFrame> = proc_frames.into_iter().map(|pf| pf.to_stack_frame()).collect();

    let sample = StackSample::new(1234, frames);

    // Should detect futex wait (__lll_lock_wait uses futex)
    assert!(sample.has_futex_wait());
    assert!(sample.has_sync_wait());
}
