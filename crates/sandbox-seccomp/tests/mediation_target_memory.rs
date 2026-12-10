// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic-mode supervisor reads the pathname a notified call names from
//! the memory of the process that made the call (the target), and acts on it
//! only while the notification is still valid.
//!
//! The pathname argument is an address in the target's address space. A
//! supervisor that dereferences it in its own memory reads whatever it holds
//! there: another string, or nothing mapped at all. The workload runs in a
//! child process under the dynamic filter, served by the crate's
//! `NotificationHandler` (see `support/supervised.rs`), so the two address
//! spaces are distinct.
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and prints only the log path on
//! failure.

#![cfg(target_os = "linux")]

#[path = "support/supervised.rs"]
mod supervised;
mod support;

use libseccomp_sys::{seccomp_notif, seccomp_notify_receive};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use supervised::{
    Exit, Fixture, TestPolicy, Workload, args, at_fdcwd, describe, handler_for, read_only, serve,
    v, wait_readable,
};
use support::TestLog;

/// The child opens a path through a string whose bytes differ between the
/// child and the parent at the same address: the parent, where the
/// supervisor runs, holds the name of a file the policy allows, the child the
/// name of one it denies. The policy must be asked about the child's file,
/// and the open must be denied.
#[test]
fn mediation_reads_the_pathname_from_the_target_not_the_supervisor() {
    let mut log = TestLog::new("mediation_reads_the_pathname_from_the_target_not_the_supervisor");
    let fixture = Fixture::new();
    let decoy = fixture.file("decoy", b"the supervisor's copy\n");
    let secret = fixture.file("secret", b"the target's copy\n");
    let (policy, record) = TestPolicy::new({
        let secret = secret.clone();
        move |request| Path::new(&request.path) != secret
    });

    let mut workload = Workload::new();
    let pathname =
        workload.private_cstr(decoy.as_os_str().as_bytes(), secret.as_os_str().as_bytes());
    let open = workload.call(libc::SYS_openat, args(&[at_fdcwd(), pathname, read_only()]));
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    assert!(
        record.asked("read", &secret),
        "the policy must be asked about the path in the target's memory ({}); {}; {}",
        secret.display(),
        record.summary(),
        log.hint()
    );
    assert!(
        !record.requests().iter().any(|request| Path::new(&request.path) == decoy),
        "the policy must not be asked about the supervisor's copy ({}); {}; {}",
        decoy.display(),
        record.summary(),
        log.hint()
    );
    assert_eq!(
        ran.result(open),
        Some(Err(libc::EACCES)),
        "the open of the denied path {} {}, expected EACCES; {}",
        secret.display(),
        describe(ran.result(open)),
        log.hint()
    );
}

/// A pathname pointer the target cannot read either is answered with
/// `EFAULT`, as the kernel answers it, without asking the policy, for the
/// open and the stat handlers alike.
#[test]
fn mediation_answers_an_unreadable_pathname_with_efault() {
    let mut log = TestLog::new("mediation_answers_an_unreadable_pathname_with_efault");
    let (policy, record) = TestPolicy::allow_all();
    // Page zero is never mapped (`vm.mmap_min_addr`), in the target or in
    // the supervisor.
    let unreadable = v(8);

    let mut workload = Workload::new();
    let (stat_buffer, _) = workload.out(std::mem::size_of::<libc::stat>());
    let open = workload.call(
        libc::SYS_openat,
        args(&[at_fdcwd(), unreadable, read_only()]),
    );
    let stat = workload.call(
        libc::SYS_newfstatat,
        args(&[at_fdcwd(), unreadable, stat_buffer, v(0)]),
    );
    let ran = workload.run_supervised(policy, &mut log);
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    for (name, step) in [("openat", open), ("newfstatat", stat)] {
        assert_eq!(
            ran.result(step),
            Some(Err(libc::EFAULT)),
            "{name} with an unreadable pathname {}, expected EFAULT; {}",
            describe(ran.result(step)),
            log.hint()
        );
    }
    assert!(
        record.requests().is_empty(),
        "no path was readable, so the policy must not be asked; {}; {}",
        record.summary(),
        log.hint()
    );
}

/// A notification the supervisor has answered is no longer valid
/// (`SECCOMP_IOCTL_NOTIF_ID_VALID` fails), as is one whose target died. Its
/// pid may by then name another process: the supervisor reads the pathname
/// through that pid, so it must check the notification after the read and
/// act on nothing it read for a stale one.
///
/// The test receives the target's notification itself and hands it to the
/// handler (`handle_received`): the control, which the policy must see. It
/// then hands the same notification in again, now stale, with its pid set to
/// this test process and its pathname pointing at an existing file's name in
/// this process's memory, as if the pid had been reused. The policy must not
/// see that file.
#[test]
fn mediation_drops_a_notification_that_is_stale_after_the_read() {
    let mut log = TestLog::new("mediation_drops_a_notification_that_is_stale_after_the_read");
    let fixture = Fixture::new();
    let control = fixture.file("control", b"control\n");
    let victim = fixture.file("victim-of-a-reused-pid", b"victim\n");
    let (policy, record) = TestPolicy::allow_all();
    let handler = handler_for(policy);
    let victim_name = CString::new(victim.as_os_str().as_bytes()).expect("a path without NUL");

    let mut workload = Workload::new();
    let control_name = workload.path(&control);
    let open = workload.call(
        libc::SYS_openat,
        args(&[at_fdcwd(), control_name, read_only()]),
    );
    let ran = workload.run_served(
        move |listener, stop| {
            let mut errors = Vec::new();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build the supervisor's runtime");
            if !wait_readable(listener, 10_000) {
                errors.push("no notification arrived".to_string());
                return errors;
            }
            // SAFETY: an all-zero `seccomp_notif` is valid and the kernel
            // requires the buffer it fills to be zeroed.
            let mut request: seccomp_notif = unsafe { std::mem::zeroed() };
            // SAFETY: `request` is a valid, writable `seccomp_notif`.
            if unsafe { seccomp_notify_receive(listener, &mut request) } != 0 {
                errors.push("receiving the notification failed".to_string());
                return errors;
            }
            if let Err(error) = runtime.block_on(handler.handle_received(listener, &request)) {
                errors.push(format!("control: {error}"));
            }
            let mut stale = request;
            stale.pid = std::process::id();
            stale.data.args[1] = victim_name.as_ptr() as u64;
            if let Err(error) = runtime.block_on(handler.handle_received(listener, &stale)) {
                errors.push(format!("stale: {error}"));
            }
            errors.extend(serve(&handler, listener, stop));
            errors
        },
        &mut log,
    );
    log.note(record.summary());

    assert_eq!(
        ran.exit,
        Exit::Code(0),
        "the child must finish; {}",
        log.hint()
    );
    assert!(
        record.asked("read", &control),
        "control: the policy must see the live notification's path {}; {}; {}",
        control.display(),
        record.summary(),
        log.hint()
    );
    assert!(
        ran.result(open).is_some_and(|result| result.is_ok()),
        "control: the allowed open {}; {}",
        describe(ran.result(open)),
        log.hint()
    );
    let leaked = record
        .requests()
        .iter()
        .any(|request| request.path.contains("victim-of-a-reused-pid"))
        || record
            .audits()
            .iter()
            .any(|entry| entry.details.to_string().contains("victim-of-a-reused-pid"));
    assert!(
        !leaked,
        "the stale notification's path, read through a pid that no longer names its target, \
         must not reach the policy or the audit; {}; {}",
        record.summary(),
        log.hint()
    );
}
