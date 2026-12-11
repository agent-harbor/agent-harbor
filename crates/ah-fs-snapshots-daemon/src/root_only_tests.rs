// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gate of the tests that need root: to mount, unmount, switch uid or
//! give a file away.
//!
//! Without root such a test has nothing to check and returns early, which
//! passes. A job that means to run them as root (the privileged CI lane, a
//! reviewer's root shell) sets `AH_REQUIRE_ROOT_TESTS=1`; then a test that
//! finds itself without root fails instead, so the job cannot pass by
//! skipping the very checks it exists to run.

/// Setting this to `1` turns every root-only test that runs without root
/// into a failure.
pub(crate) const REQUIRE_ROOT_TESTS_ENV: &str = "AH_REQUIRE_ROOT_TESTS";

/// Whether the root-only test `test` can run: true as root. Without root it
/// is skipped (false), or fails when [`REQUIRE_ROOT_TESTS_ENV`] is `1`.
pub(crate) fn running_as_root(test: &str) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    root_test_gate(
        euid,
        std::env::var_os(REQUIRE_ROOT_TESTS_ENV).as_deref(),
        test,
    )
}

/// [`running_as_root`] with the effective uid and the variable's value
/// passed in, for its own tests.
// The skip is reported on stderr, where the test harness keeps a passing
// test's output; a test has no `tracing` subscriber to send it to.
#[allow(clippy::disallowed_methods)]
fn root_test_gate(euid: u32, required: Option<&std::ffi::OsStr>, test: &str) -> bool {
    if euid == 0 {
        return true;
    }
    assert!(
        required != Some(std::ffi::OsStr::new("1")),
        "{test} needs root, and {REQUIRE_ROOT_TESTS_ENV}=1 requires every root-only test to run; \
         it runs as uid {euid}"
    );
    eprintln!("skipping {test}: it needs root (uid {euid})");
    false
}

#[cfg(test)]
mod tests {
    use super::root_test_gate;
    use std::ffi::OsStr;

    /// Root runs the test; without root it is skipped unless
    /// `AH_REQUIRE_ROOT_TESTS=1`, which makes the skip a failure.
    #[test]
    fn a_root_only_test_fails_without_root_when_root_is_required() {
        assert!(root_test_gate(0, None, "t"));
        assert!(root_test_gate(0, Some(OsStr::new("1")), "t"));
        assert!(!root_test_gate(1000, None, "t"));
        assert!(!root_test_gate(1000, Some(OsStr::new("0")), "t"));
        let required =
            std::panic::catch_unwind(|| root_test_gate(1000, Some(OsStr::new("1")), "t"));
        let message = required.expect_err("a required root-only test must fail without root");
        let message = message.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(message.contains("t needs root"), "{message}");
    }
}
