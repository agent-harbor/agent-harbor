// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Raising the daemon's open-file soft limit at startup.
//!
//! A process inherits its open-file limit from whoever started it, and on
//! macOS that is a soft `RLIMIT_NOFILE` of 256 by default. The daemon holds a
//! descriptor for every SQLite connection it has, two per connection once the
//! WAL is open, plus its sockets. On 2026-11-08 a fleet daemon on macOS
//! stopped accepting IPC connections with `Too many open files (os error 24)`,
//! and its own log could not be written, because the soft limit was still 256
//! at startup. Raising the soft limit to the hard limit at startup gives the
//! daemon the headroom the hard limit already allows, and logging the values
//! makes a low limit visible in the daemon's own log.
//!
//! The macOS rule this module follows is the one in `setrlimit(2)`: a soft
//! limit above `OPEN_MAX` (10240) is rejected even when the hard limit is
//! unlimited, so the target is capped there on macOS.

/// The soft limit the daemon ends up with, and what it was before.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NofileLimits {
    /// The soft limit the process started with.
    pub(crate) before: libc::rlim_t,
    /// The soft limit after the raise. Equal to `before` when no raise was
    /// possible or needed.
    pub(crate) after: libc::rlim_t,
    /// The hard limit, which the soft limit may not exceed.
    pub(crate) hard: libc::rlim_t,
}

/// The highest soft limit `setrlimit` accepts on macOS, `OPEN_MAX` in
/// `<sys/syslimits.h>`. Above it the call fails even when the hard limit is
/// unlimited.
#[cfg(target_os = "macos")]
const SOFT_LIMIT_CEILING: libc::rlim_t = 10_240;

/// Elsewhere the soft limit stops at 2^20 descriptors rather than the hard
/// limit when that is unlimited. An unlimited soft limit is inherited by every
/// child the daemon starts, and a child that closes descriptors up to the
/// soft limit would loop for an unbounded count. 2^20 is the cap that common
/// Linux defaults for the hard limit already reach.
#[cfg(all(unix, not(target_os = "macos")))]
const SOFT_LIMIT_CEILING: libc::rlim_t = 1 << 20;

/// Raise the soft `RLIMIT_NOFILE` to the hard limit, capped at
/// [`SOFT_LIMIT_CEILING`].
///
/// Returns the limits before and after, so the caller can log both. A process
/// whose soft limit already reaches the target is left alone and reports
/// `before == after`.
#[cfg(unix)]
pub(crate) fn raise_soft_nofile_limit() -> std::io::Result<NofileLimits> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the `rlimit` it is given and reads
    // nothing else; `current` is a valid, exclusively borrowed struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut current) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let before = current.rlim_cur;
    let hard = current.rlim_max;
    let target = hard.min(SOFT_LIMIT_CEILING);
    if before >= target {
        return Ok(NofileLimits {
            before,
            after: before,
            hard,
        });
    }
    let raised = libc::rlimit {
        rlim_cur: target,
        rlim_max: hard,
    };
    // SAFETY: `setrlimit` reads the `rlimit` it is given and changes only this
    // process's `RLIMIT_NOFILE`; `raised` is a valid struct we built above.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(NofileLimits {
        before,
        after: target,
        hard,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serial_test::serial;

    /// Read the current soft and hard limits without changing them.
    fn current_limits() -> (libc::rlim_t, libc::rlim_t) {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes into the `rlimit` it is given; `limit` is
        // a valid, exclusively borrowed struct.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        (limit.rlim_cur, limit.rlim_max)
    }

    fn set_soft(soft: libc::rlim_t, hard: libc::rlim_t) {
        let limit = libc::rlimit {
            rlim_cur: soft,
            rlim_max: hard,
        };
        // SAFETY: `setrlimit` reads the `rlimit` it is given; the tests only
        // lower the soft limit or put back the value they read, which the
        // process was already allowed to hold.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    }

    /// Restores the soft limit the test found when it ends, including when an
    /// assertion fails, so no later test in the binary runs at a lowered limit.
    struct RestoreSoftLimit {
        soft: libc::rlim_t,
        hard: libc::rlim_t,
    }

    impl Drop for RestoreSoftLimit {
        fn drop(&mut self) {
            set_soft(self.soft, self.hard);
        }
    }

    /// A daemon that inherits a low soft limit (the macOS default of 256) gets
    /// the hard limit, capped at the platform's ceiling.
    ///
    /// The soft limit is process-wide, so the test is serial with the other
    /// test that changes it, and restores the limit the process had.
    #[test]
    #[serial]
    fn a_low_inherited_soft_limit_is_raised_to_the_hard_limit() {
        let (soft, hard) = current_limits();
        let low: libc::rlim_t = 256.min(hard);
        if hard <= low {
            // Nothing above 256 is allowed here, so there is no raise to test.
            return;
        }
        let _restore = RestoreSoftLimit { soft, hard };
        set_soft(low, hard);
        let limits = raise_soft_nofile_limit().expect("raise the soft limit");
        let expected = hard.min(SOFT_LIMIT_CEILING);
        assert_eq!(
            limits.before, low,
            "the test lowered the soft limit to {low}"
        );
        assert_eq!(limits.hard, hard);
        assert_eq!(limits.after, expected);
        assert_eq!(
            current_limits().0,
            expected,
            "the process limit reflects the raise"
        );
    }

    /// A limit already at the target is left alone: the call is idempotent.
    #[test]
    #[serial]
    fn a_limit_already_at_the_target_is_not_changed() {
        let (soft, hard) = current_limits();
        let _restore = RestoreSoftLimit { soft, hard };
        let first = raise_soft_nofile_limit().expect("raise the soft limit");
        let again = raise_soft_nofile_limit().expect("raise the soft limit again");
        assert_eq!(
            again.before, first.after,
            "the second call starts where the first ended"
        );
        assert_eq!(again.after, again.before, "a second call changes nothing");
    }
}
