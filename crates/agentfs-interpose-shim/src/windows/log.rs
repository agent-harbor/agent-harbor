// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured per-hook logging for the Windows interpose shim.
//!
//! When `AGENTFS_INTERPOSE_LOG=1` is set in the spawning environment,
//! every shim hook emits one stderr line per invocation with enough
//! context to reproduce the call: the API name, the raw path the
//! application passed in, the resolved (canonicalised) path the
//! daemon saw, the daemon-request shape, and the daemon-response
//! shape (ok with FD / dir-handle / stat / etc., or error with the
//! errno / NTSTATUS the hook returned).
//!
//! ## Silent when disabled
//!
//! Logging is gated on an `AtomicBool` populated once at shim init
//! from `getenv("AGENTFS_INTERPOSE_LOG")`. Every hook invocation does a
//! single relaxed load; on the `false` fast-path the call lowers to a
//! single compare-and-branch and a return. There is no env-var read,
//! no `format!`, no heap allocation, no I/O on the hot path when the
//! channel is disabled.
//!
//! ## Format
//!
//! Each log line is structured for greppability. The shape is:
//!
//! ```text
//! [agentfs-interpose-shim] hook=<API> raw=<raw_path> resolved=<resolved|->\
//!   req=<RequestKind> outcome=<ok|error:<errno_or_status>>
//! ```
//!
//! For example:
//!
//! ```text
//! [agentfs-interpose-shim] hook=CreateFileW raw=foo.txt \
//!   resolved=C:\workspace\foo.txt req=FdOpen outcome=ok
//! [agentfs-interpose-shim] hook=NtCreateFile raw=\??\C:\workspace\bar \
//!   resolved=C:\workspace\bar req=FdOpen outcome=error:0xC0000022
//! ```
//!
//! The leading `[agentfs-interpose-shim] ` prefix matches the existing
//! init log line format in `windows/mod.rs:64` so a single grep
//! pattern catches both.

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once at shim init from `AGENTFS_INTERPOSE_LOG`. All per-hook
/// log paths consult this with a single relaxed load.
static LOG_ENABLED: AtomicBool = AtomicBool::new(false);

/// Initialise the logging gate from the environment.  Called exactly
/// once during shim init (after `init()` reads the pipe/workdir env
/// vars).  Safe to call multiple times — subsequent calls re-read the
/// env var, useful in tests.
pub fn init() {
    let enabled = std::env::var("AGENTFS_INTERPOSE_LOG").map(|v| v == "1").unwrap_or(false);
    LOG_ENABLED.store(enabled, Ordering::Release);
}

/// Cheapest possible probe: a single relaxed atomic load.  Hooks call
/// this on every invocation; when logging is off it returns `false` in
/// constant time and the calling hook short-circuits.
#[inline]
pub fn is_enabled() -> bool {
    LOG_ENABLED.load(Ordering::Relaxed)
}

/// Outcome reported by a hook for the structured log.  Kept opaque so
/// the hooks can pass either a POSIX errno (from a daemon `Error`) or
/// an NTSTATUS (from an NT-API hook) without leaking the discriminant
/// into the log format.
pub enum Outcome {
    Ok,
    /// Win32 / NTSTATUS / posix-errno value.  Rendered as hex if the
    /// high bit is set (NTSTATUS), decimal otherwise (errno / Win32).
    Error(u32),
}

impl Outcome {
    /// Convert a successful daemon response into `Ok`.  Convenience
    /// constructor so hooks can write `Outcome::from_ok()`.
    pub fn from_ok() -> Self {
        Outcome::Ok
    }
}

/// Helper: convert a `&str` into a display-form suitable for the log.
/// Empty/None inputs collapse to `-` so grep patterns don't have to
/// special-case missing fields.
fn or_dash(s: Option<&OsStr>) -> std::borrow::Cow<'_, str> {
    match s {
        Some(os) if !os.is_empty() => os.to_string_lossy(),
        _ => std::borrow::Cow::Borrowed("-"),
    }
}

/// Format an outcome for the log line.
fn outcome_str(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Ok => "ok".to_string(),
        Outcome::Error(code) => {
            if *code >= 0x8000_0000 {
                // NTSTATUS-shape — print in hex with the leading 0x so
                // the reader can match it against ntstatus.h.
                format!("error:0x{:08X}", code)
            } else {
                format!("error:{}", code)
            }
        }
    }
}

/// Emit one structured log line for a hook invocation.
///
/// `api` — the API name (e.g. `"CreateFileW"`, `"NtCreateFile"`).
/// Passed as a `&'static str` because it's always a literal at the
/// call site (no allocation).
///
/// `raw` — the path as received from the caller, before any
/// canonicalisation.  `None` for hooks that don't take a path (or
/// took the path via a base-handle the shim can't resolve).
///
/// `resolved` — the canonicalised path forwarded to the daemon, or
/// `None` when the hook either short-circuited via the skip-list /
/// out-of-scope path, or never reached the canonicalisation step.
///
/// `request_kind` — short label for the daemon request shape
/// (`"FdOpen"`, `"Stat"`, `"Rename"`, …).  Pass `"none"` for hooks
/// that short-circuit without ever sending a daemon request (e.g.
/// skip-list pass-through).
///
/// `outcome` — what the hook returned.  See [`Outcome`].
///
/// The function does NOTHING if `AGENTFS_INTERPOSE_LOG` is unset / 0
/// (the silent-when-disabled invariant).
pub fn log_hook(
    api: &'static str,
    raw: Option<&OsStr>,
    resolved: Option<&OsStr>,
    request_kind: &'static str,
    outcome: Outcome,
) {
    // Fast path: a single relaxed load.  Constant-time return when
    // logging is off.  The `#[inline]` on `is_enabled` lets LLVM lower
    // this to a single load+test+branch in callers.
    if !is_enabled() {
        return;
    }
    log_hook_inner(api, raw, resolved, request_kind, outcome);
}

/// Out-of-line slow path so the fast-path branch in `log_hook` is
/// just a load + branch.  Marked `#[cold]` so the compiler keeps it
/// out of the hot icache.
#[cold]
fn log_hook_inner(
    api: &'static str,
    raw: Option<&OsStr>,
    resolved: Option<&OsStr>,
    request_kind: &'static str,
    outcome: Outcome,
) {
    let raw_s = or_dash(raw);
    let resolved_s = or_dash(resolved);
    let outcome_s = outcome_str(&outcome);
    eprintln!(
        "[agentfs-interpose-shim] hook={} raw={} resolved={} req={} outcome={}",
        api, raw_s, resolved_s, request_kind, outcome_s
    );
}

/// Variant of `log_hook` that accepts `&str` raw/resolved arguments.
/// Most Win32/NT hooks have already decoded the UTF-16 path to a
/// `String` by the time they decide to log, so this avoids a redundant
/// OsStr round-trip.
pub fn log_hook_str(
    api: &'static str,
    raw: Option<&str>,
    resolved: Option<&str>,
    request_kind: &'static str,
    outcome: Outcome,
) {
    if !is_enabled() {
        return;
    }
    let raw_os = raw.map(OsStr::new);
    let resolved_os = resolved.map(OsStr::new);
    log_hook_inner(api, raw_os, resolved_os, request_kind, outcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_str_ok() {
        assert_eq!(outcome_str(&Outcome::Ok), "ok");
    }

    #[test]
    fn outcome_str_low_code_decimal() {
        // Posix errno / Win32 error code: decimal.
        assert_eq!(outcome_str(&Outcome::Error(5)), "error:5");
        assert_eq!(outcome_str(&Outcome::Error(32)), "error:32");
    }

    #[test]
    fn outcome_str_ntstatus_hex() {
        // STATUS_OBJECT_NAME_NOT_FOUND = 0xC0000034 — high bit set, hex form.
        assert_eq!(outcome_str(&Outcome::Error(0xC0000034)), "error:0xC0000034");
    }

    #[test]
    fn or_dash_replaces_empty_with_dash() {
        let empty = std::ffi::OsString::from("");
        assert_eq!(or_dash(Some(empty.as_os_str())), "-");
        assert_eq!(or_dash(None), "-");
    }

    #[test]
    fn or_dash_passes_through_non_empty() {
        let s = std::ffi::OsString::from("foo");
        assert_eq!(or_dash(Some(s.as_os_str())), "foo");
    }

    #[test]
    fn log_hook_silent_when_disabled() {
        // We can't easily capture stderr from inside the test process
        // without third-party dependencies, but we CAN verify the
        // fast-path branch returns without touching the formatter.
        // The relaxed load + branch is the only observable effect when
        // disabled.  This test pins the public API contract: the
        // function is callable with arbitrary arguments and returns
        // without panicking.
        LOG_ENABLED.store(false, Ordering::Release);
        log_hook(
            "test_api",
            Some(OsStr::new("foo")),
            Some(OsStr::new("bar")),
            "Stat",
            Outcome::Ok,
        );
        log_hook_str(
            "test_api",
            Some("foo"),
            Some("bar"),
            "Stat",
            Outcome::Error(5),
        );
    }

    #[test]
    fn init_reads_env() {
        // Save and restore the env var so the test doesn't leak into
        // siblings.  init() reads AGENTFS_INTERPOSE_LOG=1 ⇒ enabled.
        let prior = std::env::var_os("AGENTFS_INTERPOSE_LOG");
        // SAFETY: process-wide env mutation; this test is sensitive to
        // parallel execution but the result is observable only through
        // LOG_ENABLED which we restore at the end.
        unsafe {
            std::env::set_var("AGENTFS_INTERPOSE_LOG", "1");
        }
        init();
        assert!(is_enabled());
        unsafe {
            std::env::set_var("AGENTFS_INTERPOSE_LOG", "0");
        }
        init();
        assert!(!is_enabled());
        // Restore.
        unsafe {
            match prior {
                Some(v) => std::env::set_var("AGENTFS_INTERPOSE_LOG", v),
                None => std::env::remove_var("AGENTFS_INTERPOSE_LOG"),
            }
        }
        // Re-init so the rest of the test process observes the restored value.
        init();
    }
}
