// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Observing the kernel's pointer-authentication decision for an `arm64e`
//! image (see the crate documentation for why it must be observed).
//!
//! The image is started suspended (`POSIX_SPAWN_START_SUSPENDED`: neither it
//! nor dyld runs one instruction), its apple strings are read back through
//! `KERN_PROCARGS2`, and the process is killed and reaped. This runs inside
//! whatever process is about to `exec` the image — often a child a shell just
//! forked — so it must never block that process:
//!
//! * **The kill is re-sent, and the reaping polled and bounded.** macOS
//!   occasionally loses the first `SIGKILL` sent to a process started
//!   suspended (about one probe in two hundred; re-sending it a few
//!   milliseconds later has always worked). A blocking `waitpid` after a lost
//!   kill waits forever, with the suspended process its child. So the reaping
//!   polls (`WNOHANG`), re-sends `SIGKILL` every [`RESEND_EVERY`], and gives up
//!   after [`GIVE_UP_AFTER`]. The observation itself is complete before the
//!   kill, so giving up on the reaping never discards it.
//! * **A process another waiter reaps is gone.** A host with its own reaper
//!   (a `SIGCHLD` handler or a thread calling `wait(-1)`) may collect the
//!   probe first; `ECHILD` ends the reaping.
//! * **A decision that cannot be observed** — the spawn or the read-back
//!   failed — is [`Decision::Unobserved`], which the verdict treats as
//!   incompatible: see [`crate::Incompatibility::PointerAuthenticationUnobserved`].
//!
//! Each image is observed once per table ([`crate::shared_cache`]): a shell
//! observes `/bin/date` once, not in every child it forks for it.

use std::ffi::CStr;
use std::time::{Duration, Instant};

use crate::shared_cache::{self, FileKey, Outcome};

/// The apple string the kernel passes a process it runs with pointer
/// authentication disabled (XNU `exec_add_apple_strings`).
const PTRAUTH_DISABLED: &[u8] = b"ptrauth_disabled=1";

/// How often an unreaped probe is sent `SIGKILL` again.
pub(crate) const RESEND_EVERY: Duration = Duration::from_millis(5);
/// How long a probe is waited for before the reaping is given up.
pub(crate) const GIVE_UP_AFTER: Duration = Duration::from_secs(1);
/// The longest single sleep between polls.
const MAX_NAP: Duration = Duration::from_millis(1);

/// What the kernel decided for an image, as far as it could be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// The image runs with pointer authentication disabled: it loads
    /// `arm64` libraries.
    Disabled,
    /// It runs with pointer authentication enabled: it does not.
    Enabled,
    /// The image is set-user-ID or set-group-ID: dyld ignores the insertion,
    /// so there is nothing to decide.
    SetId,
    /// The decision could not be observed.
    Unobserved,
}

/// How a probe is disposed of: the signal sent while polling (tests send
/// none, to reach the bound), how often it is re-sent, and the bound.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Disposal {
    pub(crate) signal: libc::c_int,
    pub(crate) resend_every: Duration,
    pub(crate) give_up_after: Duration,
}

/// The production disposal.
pub(crate) const DISPOSAL: Disposal = Disposal {
    signal: libc::SIGKILL,
    resend_every: RESEND_EVERY,
    give_up_after: GIVE_UP_AFTER,
};

/// After the bound, `SIGKILL` is still re-sent for this long (with a
/// polling signal other than `SIGKILL` this is what kills the probe).
const LAST_RESORT: Duration = Duration::from_millis(200);

/// Probes spawned by this process (tests count them).
#[cfg(test)]
pub(crate) static PROBES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Signals re-sent to unreaped probes by this process (tests report it).
#[cfg(test)]
static RESENT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The kernel's decision for the image at `path`, from this process's
/// shared table or observed (and recorded there).
pub(crate) fn pointer_authentication(path: &CStr) -> Decision {
    let Some(stat) = crate::macho::regular_file_stat(path) else {
        return Decision::Unobserved;
    };
    if (stat.st_mode & (libc::S_ISUID | libc::S_ISGID)) != 0 {
        return Decision::SetId;
    }
    let key = FileKey::of(&stat);
    let table = shared_cache::table();
    if let Some(outcome) = table.and_then(|table| table.lookup(&key)) {
        return match outcome {
            Outcome::PointerAuthenticationDisabled => Decision::Disabled,
            Outcome::PointerAuthenticationEnabled => Decision::Enabled,
        };
    }
    let decision = observe(path, &DISPOSAL);
    let outcome = match decision {
        Decision::Disabled => Some(Outcome::PointerAuthenticationDisabled),
        Decision::Enabled => Some(Outcome::PointerAuthenticationEnabled),
        // Not recorded: a failed spawn is cheap to retry, and may succeed.
        Decision::SetId | Decision::Unobserved => None,
    };
    if let (Some(table), Some(outcome)) = (table, outcome) {
        table.insert(&key, outcome);
    }
    decision
}

/// Observe the decision for `path` (uncached), disposing of the probe as
/// `disposal` says.
pub(crate) fn observe(path: &CStr, disposal: &Disposal) -> Decision {
    let Some(pid) = spawn_suspended(path) else {
        return Decision::Unobserved;
    };
    let decision = match read_pointer_authentication(pid) {
        Some(true) => Decision::Disabled,
        Some(false) => Decision::Enabled,
        None => Decision::Unobserved,
    };
    dispose(pid, disposal);
    decision
}

/// Start `path` suspended, with no arguments beyond its name and an empty
/// environment.
pub(crate) fn spawn_suspended(path: &CStr) -> Option<libc::pid_t> {
    // SAFETY: plain libc calls on locally owned, initialised values; the
    // attribute object is destroyed on every path.
    unsafe {
        let mut attributes: libc::posix_spawnattr_t = std::ptr::null_mut();
        if libc::posix_spawnattr_init(&mut attributes) != 0 {
            return None;
        }
        let flags = (libc::POSIX_SPAWN_START_SUSPENDED | libc::POSIX_SPAWN_CLOEXEC_DEFAULT)
            as libc::c_short;
        let mut pid: libc::pid_t = 0;
        let argv = [path.as_ptr().cast_mut(), std::ptr::null_mut()];
        let envp = [std::ptr::null_mut::<libc::c_char>()];
        let spawned = libc::posix_spawnattr_setflags(&mut attributes, flags) == 0
            && libc::posix_spawn(
                &mut pid,
                path.as_ptr(),
                std::ptr::null(),
                &attributes,
                argv.as_ptr(),
                envp.as_ptr(),
            ) == 0;
        libc::posix_spawnattr_destroy(&mut attributes);
        #[cfg(test)]
        if spawned {
            PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        spawned.then_some(pid)
    }
}

/// Kill the probe `pid` and reap it without ever blocking: poll, re-send
/// the signal, give up at the bound — after which `SIGKILL` is re-sent for a
/// last short while, so a probe is never left suspended. Returns whether the
/// probe is gone (reaped here, or by another waiter of this process).
pub(crate) fn dispose(pid: libc::pid_t, disposal: &Disposal) -> bool {
    let bound = Instant::now() + disposal.give_up_after;
    if reap_until(pid, disposal.signal, disposal.resend_every, bound) {
        return true;
    }
    reap_until(
        pid,
        libc::SIGKILL,
        disposal.resend_every,
        Instant::now() + LAST_RESORT,
    )
}

fn reap_until(
    pid: libc::pid_t,
    signal: libc::c_int,
    resend_every: Duration,
    deadline: Instant,
) -> bool {
    send(pid, signal);
    let mut sent = Instant::now();
    let mut nap = Duration::from_micros(20);
    loop {
        if reaped(pid) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        if now.duration_since(sent) >= resend_every {
            send(pid, signal);
            sent = now;
            #[cfg(test)]
            RESENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        sleep(nap.min(deadline - now));
        nap = (nap * 2).min(MAX_NAP);
    }
}

fn send(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: signals the probe this process spawned (signal 0 sends none).
    unsafe {
        libc::kill(pid, signal);
    }
}

/// Whether `pid` has been reaped: here, now, or already by another waiter.
fn reaped(pid: libc::pid_t) -> bool {
    loop {
        let mut status = 0;
        // SAFETY: `status` is writable; `WNOHANG` never blocks.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if result == pid {
            return true;
        }
        if result == 0 {
            return false;
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => {}
            // `ECHILD`: no such child any more — collected by another waiter
            // (a `SIGCHLD` handler, a reaper thread) or auto-reaped.
            _ => return true,
        }
    }
}

fn sleep(duration: Duration) {
    let request = libc::timespec {
        tv_sec: duration.as_secs() as libc::time_t,
        tv_nsec: libc::c_long::from(duration.subsec_nanos()),
    };
    // SAFETY: `request` is valid; an interrupted sleep just ends early.
    unsafe {
        libc::nanosleep(&request, std::ptr::null_mut());
    }
}

/// Whether the apple strings of the (suspended) process `pid`, which was
/// started with an empty environment, say pointer authentication is
/// disabled.
fn read_pointer_authentication(pid: libc::pid_t) -> Option<bool> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: a size query (null buffer).
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || size == 0
    {
        return None;
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: the buffer is `size` bytes long.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    buffer.truncate(size);
    Some(apple_strings_disable_pointer_authentication(&buffer))
}

/// Parse a `KERN_PROCARGS2` buffer — `argc`, the executable path, NUL
/// padding, `argc` arguments, the environment (empty here), then the apple
/// strings — for [`PTRAUTH_DISABLED`] after the arguments.
pub(crate) fn apple_strings_disable_pointer_authentication(buffer: &[u8]) -> bool {
    let Some(argc) = buffer.get(..4).and_then(|bytes| bytes.try_into().ok()) else {
        return false;
    };
    let argc = i32::from_ne_bytes(argc).max(0) as usize;
    let rest = &buffer[4..];
    let Some(path_end) = rest.iter().position(|byte| *byte == 0) else {
        return false;
    };
    let mut strings = rest[path_end..].split(|byte| *byte == 0).filter(|string| !string.is_empty());
    for _ in 0..argc {
        if strings.next().is_none() {
            return false;
        }
    }
    strings.any(|string| string == PTRAUTH_DISABLED)
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::sync::atomic::Ordering;

    use super::*;

    /// The apple strings are read after the arguments only: an argument
    /// spelled like the marker is not the kernel's decision.
    #[test]
    fn apple_strings_are_read_after_the_arguments() {
        let procargs = |argc: i32, strings: &[&str]| {
            let mut buffer = argc.to_ne_bytes().to_vec();
            buffer.extend_from_slice(b"/bin/x\0\0\0\0");
            for string in strings {
                buffer.extend_from_slice(string.as_bytes());
                buffer.push(0);
            }
            buffer
        };
        assert!(apple_strings_disable_pointer_authentication(&procargs(
            1,
            &["/bin/x", "ptr_munge=", "ptrauth_disabled=1"]
        )));
        assert!(!apple_strings_disable_pointer_authentication(&procargs(
            1,
            &["/bin/x", "ptr_munge=", "security_config=0x1a"]
        )));
        assert!(!apple_strings_disable_pointer_authentication(&procargs(
            2,
            &["/bin/x", "ptrauth_disabled=1", "ptr_munge="]
        )));
    }

    fn date() -> CString {
        CString::new("/bin/date").expect("path")
    }

    /// Whether `pid` still names a process (a zombie counts).
    fn exists(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Run `work` on a thread and fail — rather than hang the test run — if
    /// it does not finish within `limit`.
    fn within<T: Send + 'static>(
        limit: Duration,
        what: &str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(work());
        });
        match finished.recv_timeout(limit) {
            Ok(value) => value,
            Err(_) => panic!("{what} did not finish within {limit:?}: a probe hung"),
        }
    }

    /// The timeout path: a probe the polling signal does not kill (here no
    /// signal at all) is given up on at the bound — the caller is never
    /// blocked longer — and then killed by the last-resort `SIGKILL`s, so no
    /// suspended process is left behind.
    #[test]
    fn test_an_unkillable_probe_is_given_up_at_the_bound_and_then_killed() {
        let pid = spawn_suspended(&date()).expect("spawn suspended");
        let started = Instant::now();
        let gone = within(Duration::from_secs(10), "the disposal", move || {
            dispose(
                pid,
                &Disposal {
                    signal: 0,
                    resend_every: Duration::from_millis(5),
                    give_up_after: Duration::from_millis(150),
                },
            )
        });
        let took = started.elapsed();
        assert!(gone, "the last-resort SIGKILL reaped the probe");
        assert!(
            took >= Duration::from_millis(150) && took < Duration::from_secs(2),
            "the polling gave up at its bound, then the probe was killed: {took:?}"
        );
        assert!(!exists(pid), "no suspended (or zombie) probe is left");
    }

    /// A probe another waiter of the process reaped first (a `SIGCHLD`
    /// handler, a reaper thread) ends the disposal at once.
    #[test]
    fn a_probe_reaped_elsewhere_is_gone() {
        let pid = spawn_suspended(&date()).expect("spawn suspended");
        send(pid, libc::SIGKILL);
        let mut status = 0;
        // SAFETY: reaping the child this test spawned, as a host would.
        while unsafe { libc::waitpid(pid, &mut status, 0) } != pid {}
        let started = Instant::now();
        assert!(dispose(pid, &DISPOSAL));
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    /// Thousands of uncached observations, in this process and in forked
    /// children, all finish: no probe ever blocks its caller (a lost first
    /// `SIGKILL` is re-sent), and every one is reaped.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn test_probing_never_hangs_under_stress() {
        const IN_PROCESS: usize = 10_000;
        const FORKED: usize = 1_000;
        const PER_CHILD: usize = 3;
        let (in_process, forked) = within(Duration::from_secs(240), "the stress run", || {
            let path = date();
            let mut enabled = 0usize;
            for _ in 0..IN_PROCESS {
                if observe(&path, &DISPOSAL) == Decision::Enabled {
                    enabled += 1;
                }
            }
            let mut children_ok = 0usize;
            for _ in 0..FORKED {
                // SAFETY: the child only probes (posix_spawn, sysctl, kill,
                // waitpid, nanosleep) and `_exit`s.
                let child = unsafe { libc::fork() };
                if child == 0 {
                    let all =
                        (0..PER_CHILD).all(|_| observe(&path, &DISPOSAL) == Decision::Enabled);
                    // SAFETY: ends the forked child without running destructors.
                    unsafe { libc::_exit(if all { 0 } else { 1 }) };
                }
                assert!(child > 0, "fork");
                let mut status = 0;
                // SAFETY: waits for the child forked above; it is bounded by
                // its own probes, and the test by `within`.
                while unsafe { libc::waitpid(child, &mut status, 0) } != child {}
                if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                    children_ok += 1;
                }
            }
            (enabled, children_ok)
        });
        // How often a probe outlived its first SIGKILL here (the forked
        // children's re-sends are their own): diagnostic, in the test's log.
        let log_dir = std::env::temp_dir().join("exec-image-compat-test-logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let log = log_dir.join(format!("probing_under_stress-{}.log", std::process::id()));
        let _ = std::fs::write(
            &log,
            format!(
                "in-process probes: {IN_PROCESS}, forked children: {FORKED} x {PER_CHILD}\n\
                 signals re-sent to unreaped probes in this process: {}\n",
                RESENT.load(Ordering::Relaxed)
            ),
        );
        assert_eq!(
            in_process,
            IN_PROCESS,
            "every in-process probe observed /bin/date (log {})",
            log.display()
        );
        assert_eq!(
            forked,
            FORKED,
            "every forked child's probes observed /bin/date (log {})",
            log.display()
        );
    }

    /// What a forked child observes is found by its parent and by the
    /// parent's later children without probing again; a changed file is a
    /// new key.
    #[cfg(target_arch = "aarch64")]
    #[test]
    fn observations_made_in_forked_children_reach_the_parent() {
        // The table this process forks with (as the propagation hooks make
        // it at library load).
        let _ = shared_cache::table().expect("a shared table");
        // An arm64e image no other test of this binary observes.
        let path = CString::new("/usr/bin/cmp").expect("path");
        // SAFETY: the child only observes and `_exit`s.
        let child = unsafe { libc::fork() };
        if child == 0 {
            let decision = pointer_authentication(&path);
            // SAFETY: ends the forked child.
            unsafe { libc::_exit(if decision == Decision::Enabled { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        while unsafe { libc::waitpid(child, &mut status, 0) } != child {}
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
        let probes = PROBES.load(Ordering::Relaxed);
        assert_eq!(pointer_authentication(&path), Decision::Enabled);
        assert_eq!(
            PROBES.load(Ordering::Relaxed),
            probes,
            "the parent found its child's observation without probing"
        );
    }
}
