// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running out of file descriptors is a passing condition: every launch that
//! hits it fails as a transient spawn failure (backoff and retry), never as
//! the persistent "containment unavailable" or "integrity failure" that halts
//! a child until an operator resets it — and once descriptors are available
//! again, the launch succeeds. Re-review 3 showed both halts: with no
//! descriptor free, `/proc/self/status` could not be opened and was reported
//! as a foreign `/proc`; with six free, the control socket could not be
//! created and the reaper was reported unusable.
//!
//! The test lowers this process's `RLIMIT_NOFILE` and fills every free
//! descriptor, so it runs in a child process of this unit-test binary
//! (`test_reaper::rerun`): nothing else shares the limit or the table.

use std::ffi::OsStr;
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::Duration;

use super::child;
use crate::process::walk::{self, ProcCheck};
use crate::process::{
    HostOptions, LaunchError, Launched, LinuxCgroupUse, ProcUnreadable, ReaperExecutable, imp,
    launch,
};
use crate::test_log::{UnitLog, ensure, logged};

const ROLE: &str = "AHPH_DESCRIPTORS_ROLE";
/// Free descriptors swept: from none to more than a launch needs at once
/// (the stdio pipes, control socket and event pipe, the image and the
/// descriptors parked for `posix_spawn`, about 30).
const SWEEP: usize = 48;

#[test]
fn running_out_of_descriptors_is_transient_and_launches_recover() {
    let name = "running_out_of_descriptors_is_transient_and_launches_recover";
    logged(name, |log| {
        if std::env::var(ROLE).as_deref() == Ok("owner") {
            return owner(log);
        }
        let (status, output) = crate::test_reaper::rerun(
            module_path!(),
            name,
            &[(ROLE, OsStr::new("owner"))],
            Duration::from_secs(600),
        )?;
        log.line(format!("owner process: {status:?}\n{output}"));
        ensure!(
            log,
            status.is_some_and(|status| status.success()),
            "the owner process failed: {status:?}"
        );
        let judged = crate::test_reaper::ran_exactly_once(&output, module_path!(), name);
        ensure!(
            log,
            judged.is_ok(),
            "the re-run did not run exactly `{name}` once: {judged:?}"
        );
        Ok(())
    });
}

/// Lower the soft descriptor limit to 256 and fill every free descriptor
/// below it, then close the `free` highest again. Returns the held
/// descriptors and the previous limit.
fn exhaust(free: usize) -> Result<(Vec<OwnedFd>, libc::rlimit), String> {
    // SAFETY: plain data and syscalls.
    let previous = unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return Err("getrlimit".into());
        }
        let lowered = libc::rlimit {
            rlim_cur: 256,
            rlim_max: limit.rlim_max,
        };
        if libc::setrlimit(libc::RLIMIT_NOFILE, &lowered) != 0 {
            return Err("setrlimit".into());
        }
        limit
    };
    let mut held = Vec::new();
    while let Ok(file) = std::fs::File::open("/dev/null") {
        held.push(OwnedFd::from(file));
        if held.len() > 4096 {
            restore(previous);
            return Err("no descriptor limit".into());
        }
    }
    held.sort_by_key(AsRawFd::as_raw_fd);
    for _ in 0..free {
        held.pop();
    }
    Ok((held, previous))
}

fn restore(previous: libc::rlimit) {
    // SAFETY: plain syscall.
    unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &previous) };
}

/// How a launch ended, for the log and the verdict.
fn class(launched: &Result<Launched, LaunchError>) -> &'static str {
    match launched {
        Ok(_) => "launched",
        Err(LaunchError::Spawn(_)) => "transient",
        Err(LaunchError::Integrity(_)) => "PERSISTENT integrity",
        Err(LaunchError::Containment(_)) => "PERSISTENT containment",
    }
}

/// In the child: launch with 0..SWEEP descriptors free, then with all back.
fn owner(log: &UnitLog) -> Result<(), String> {
    // Built before the shortage: the runtime's own descriptors.
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let _entered = runtime.enter();
    let native = std::fs::read(crate::test_tools::tool("sleep")?).map_err(|e| e.to_string())?;
    // Staged as `sleep`, not `tool`: the dev shell's `sleep` is a symlink to
    // multi-call `coreutils`, which reads `argv[0]` and exits at once under
    // any other name, so `600` would not be a sleeping child at all.
    let (_dir, plan) = super::planned_named(&native, &["600"], "sleep")?;
    let child = child(&plan)?;
    let reaper = ReaperExecutable::Path(crate::test_reaper::reaper_executable()?);
    let options = |linux_cgroup| HostOptions {
        linux_cgroup,
        reaper: reaper.clone(),
    };
    // 30s was not enough for the reaper to confirm retirement on a runner
    // finishing 21194 tests while this test holds the process's descriptor
    // table at its limit -- the one condition under which every step the
    // reaper takes (open the cgroup, walk it, report) is itself competing for
    // descriptors (run 44375024563, job 135062897450: "the reaper did not
    // confirm retirement within the timeout", and the owner then failed).
    // The bound exists so a reaper that never confirms fails this test rather
    // than hanging it; what the test asserts is that the shortage was
    // transient and the launch recovered, and those assertions are unchanged.
    let retire_timeout = Duration::from_secs(180);
    let retire = |launched: Result<Launched, LaunchError>| -> Result<(), String> {
        if let Ok(launched) = launched {
            runtime
                .block_on(launched.tree.retire(retire_timeout))
                .map_err(|e| format!("retiring a launched child: {e}"))?;
        }
        Ok(())
    };
    let mut persistent = Vec::new();
    // Re-review 3's two cases: staged first, then launched with no
    // descriptor free (the `/proc` check) and with six (the control socket).
    for free in [0, 6] {
        let staged = imp::stage(child).map_err(|e| format!("{e:?}"))?;
        let (held, previous) = exhaust(free)?;
        let check = walk::proc_check();
        let launched = imp::launch(child, staged, options(LinuxCgroupUse::Never));
        drop(held);
        restore(previous);
        // Its own error, and a diagnostic that says what could not be read.
        let unreadable = matches!(
            &launched,
            Err(LaunchError::Spawn(error))
                if error.get_ref().and_then(|inner| inner.downcast_ref::<ProcUnreadable>()).is_some()
                    && error.to_string().contains("/proc/self/status could not be read")
        );
        log.line(format!(
            "staged, {free} free: /proc check {check:?}; {} {:?}",
            class(&launched),
            launched.as_ref().err()
        ));
        if class(&launched).starts_with("PERSISTENT") {
            persistent.push(format!("staged, {free} free"));
        }
        if free == 0 && cfg!(target_os = "linux") {
            ensure!(
                log,
                check == ProcCheck::Unreadable(libc::EMFILE) && unreadable,
                "an unreadable /proc/self/status was not reported as such: {check:?}"
            );
        }
        retire(launched)?;
    }
    // Whole launches (staging included), under each containment the
    // platform offers, with 0..=SWEEP descriptors free.
    let choices: &[LinuxCgroupUse] = if cfg!(target_os = "linux") {
        &[LinuxCgroupUse::Never, LinuxCgroupUse::WhenWritable]
    } else {
        &[LinuxCgroupUse::Never]
    };
    let mut outcomes = Vec::new();
    for choice in choices {
        for free in 0..=SWEEP {
            let (held, previous) = exhaust(free)?;
            let launched = launch(child, options(*choice));
            drop(held);
            restore(previous);
            let class = class(&launched);
            if class.starts_with("PERSISTENT") {
                persistent.push(format!(
                    "{choice:?}, {free} free: {:?}",
                    launched.as_ref().err()
                ));
            }
            outcomes.push((*choice, free, class));
            retire(launched)?;
        }
    }
    log.line(format!("sweep: {outcomes:?}"));
    // Descriptors back: the launch succeeds, with nothing reset.
    let recovered = launch(child, options(LinuxCgroupUse::WhenWritable));
    let recovered_class = class(&recovered);
    log.line(format!("all descriptors back: {recovered_class}"));
    retire(recovered)?;
    ensure!(
        log,
        persistent.is_empty(),
        "a passing shortage of descriptors halted the child for good: {persistent:?}"
    );
    ensure!(
        log,
        outcomes.iter().any(|(_, free, class)| *free == 0 && *class == "transient"),
        "no launch failed for want of a descriptor"
    );
    ensure!(
        log,
        recovered_class == "launched",
        "the launch did not recover once descriptors were back"
    );
    Ok(())
}
