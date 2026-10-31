// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two inputs of server synchronization that a multi-daemon test on one
//! host must vary (milestone AL16 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! * **The device id.** Two daemons on one host derive the same device id
//!   (Executor-Enrollment.md §2.4.3 hashes the machine id and the OS user),
//!   so a test that runs two of them gives each its own through
//!   [`DEVICE_ID_OVERRIDE_ENV`].
//! * **The device clock.** A test cannot move a real process's clock, so a
//!   daemon's sync worker adds [`CLOCK_OFFSET_ENV`] milliseconds to the time
//!   it sends (`sent_at_ms`) and records against, which is what a device with
//!   a wrong clock does.
//!
//! * **The round period** (milestone AL39). A test that shows a reading
//!   reaches the hub on its write, not on the next round, raises the sync
//!   worker's round period through [`ROUND_PERIOD_OVERRIDE_ENV`], so a push
//!   that waited for the round would miss the test's deadline.
//! * **An older hub** (milestone AL39). A hub that predates AL39 ignores the
//!   batch's `facts`, `roster` and `device_status` and names none of them in
//!   its acknowledgement; a `test-support` hub given
//!   [`HUB_IGNORES_BATCH_MEMBERS_ENV`] does the same, so the device's
//!   `hub_partial` state is tested against a real process.
//!
//! All are read only in a build with the `test-support` feature, which only
//! test builds enable (`ah-cli`'s dev-dependency, `ah-cli`'s
//! `account-limits-test-support` feature for the test recipes' `ah`). A
//! shipped daemon reads none: a device id chosen by the environment would
//! let a process post under another device's identity, a clock offset would
//! make it misreport its observations, and a hub that drops what devices push
//! would lose their facts.

/// Environment variable naming the device id a `test-support` daemon uses
/// for its account limits (1-128 lowercase hexadecimal characters).
pub const DEVICE_ID_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_DEVICE_ID";

/// Environment variable holding the milliseconds a `test-support` daemon's
/// sync worker adds to its clock (may be negative).
pub const CLOCK_OFFSET_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_CLOCK_OFFSET_MS";

/// Environment variable holding the milliseconds between two sync rounds of a
/// `test-support` daemon's worker, in place of the 5 s floor (milestone AL39).
pub const ROUND_PERIOD_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_SYNC_ROUND_MS";

/// Environment variable that makes a `test-support` hub ignore a batch's
/// AL39 members (`facts`, `roster`, `device_status`) and acknowledge none, as
/// a hub older than AL39 does. Any non-empty value but `0` turns it on.
pub const HUB_IGNORES_BATCH_MEMBERS_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_HUB_IGNORES_MEMBERS";

/// Whether `value` has the shape of a device id: 1-128 lowercase hexadecimal
/// characters (Executor-Enrollment.md §2.4.3 renders 32).
pub fn is_device_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The device id [`DEVICE_ID_OVERRIDE_ENV`] names, in a `test-support` build
/// only, and only when it is a well-formed device id; `None` otherwise.
pub fn device_id_override() -> Option<String> {
    #[cfg(feature = "test-support")]
    {
        std::env::var(DEVICE_ID_OVERRIDE_ENV).ok().filter(|value| is_device_id(value))
    }
    #[cfg(not(feature = "test-support"))]
    {
        None
    }
}

/// The clock offset [`CLOCK_OFFSET_ENV`] names, in a `test-support` build
/// only; `0` otherwise and for a value that is not an integer.
pub fn clock_offset_ms() -> i64 {
    #[cfg(feature = "test-support")]
    {
        std::env::var(CLOCK_OFFSET_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<i64>().ok())
            .unwrap_or(0)
    }
    #[cfg(not(feature = "test-support"))]
    {
        0
    }
}

/// The round period [`ROUND_PERIOD_OVERRIDE_ENV`] names, in a `test-support`
/// build only, and only for a positive integer; `None` otherwise.
pub fn round_period_override_ms() -> Option<u64> {
    #[cfg(feature = "test-support")]
    {
        std::env::var(ROUND_PERIOD_OVERRIDE_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|value| *value > 0)
    }
    #[cfg(not(feature = "test-support"))]
    {
        None
    }
}

/// Whether [`HUB_IGNORES_BATCH_MEMBERS_ENV`] is set, in a `test-support`
/// build only; `false` in every shipped build.
pub fn hub_ignores_batch_members() -> bool {
    #[cfg(feature = "test-support")]
    {
        std::env::var(HUB_IGNORES_BATCH_MEMBERS_ENV)
            .is_ok_and(|value| !value.trim().is_empty() && value.trim() != "0")
    }
    #[cfg(not(feature = "test-support"))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AL16 review: a build without `test-support` (every shipped `ah`)
    /// reads neither override, so no environment variable can make a daemon
    /// post under another device's id or misreport its clock. Each test runs
    /// in its own process under nextest, so setting the variables is
    /// isolated.
    #[cfg(not(feature = "test-support"))]
    #[test]
    fn a_shipped_build_reads_no_sync_override() {
        std::env::set_var(DEVICE_ID_OVERRIDE_ENV, "0123456789abcdef0123456789abcdef");
        std::env::set_var(ROUND_PERIOD_OVERRIDE_ENV, "60000");
        std::env::set_var(HUB_IGNORES_BATCH_MEMBERS_ENV, "1");
        std::env::set_var(CLOCK_OFFSET_ENV, "600000");
        assert_eq!(device_id_override(), None);
        assert_eq!(clock_offset_ms(), 0);
        assert_eq!(round_period_override_ms(), None);
        assert!(!hub_ignores_batch_members());
    }

    /// The `test-support` counterpart: a well-formed id and an integer offset
    /// are honoured; a malformed id is not.
    #[cfg(feature = "test-support")]
    #[test]
    fn a_test_support_build_honours_only_a_well_formed_device_id() {
        std::env::set_var(DEVICE_ID_OVERRIDE_ENV, "0123456789abcdef0123456789abcdef");
        std::env::set_var(CLOCK_OFFSET_ENV, "-600000");
        assert_eq!(
            device_id_override().as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(clock_offset_ms(), -600_000);
        std::env::set_var(DEVICE_ID_OVERRIDE_ENV, "proxy:1");
        assert_eq!(device_id_override(), None);
    }

    #[test]
    fn a_device_id_is_lowercase_hex_of_bounded_length() {
        assert!(is_device_id("0123456789abcdef0123456789abcdef"));
        assert!(!is_device_id(""));
        assert!(!is_device_id("ABCDEF"));
        assert!(!is_device_id("proxy:1"));
        assert!(!is_device_id(&"a".repeat(129)));
    }
}
