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
//! Both are read only in a build with the `test-support` feature, which only
//! test builds enable (`ah-cli`'s dev-dependency, `ah-cli`'s
//! `account-limits-test-support` feature for the test recipes' `ah`). A
//! shipped daemon reads neither: a device id chosen by the environment would
//! let a process post under another device's identity, and a clock offset
//! would make it misreport its observations.

/// Environment variable naming the device id a `test-support` daemon uses
/// for its account limits (1-128 lowercase hexadecimal characters).
pub const DEVICE_ID_OVERRIDE_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_DEVICE_ID";

/// Environment variable holding the milliseconds a `test-support` daemon's
/// sync worker adds to its clock (may be negative).
pub const CLOCK_OFFSET_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_CLOCK_OFFSET_MS";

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
        std::env::set_var(CLOCK_OFFSET_ENV, "600000");
        assert_eq!(device_id_override(), None);
        assert_eq!(clock_offset_ms(), 0);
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
