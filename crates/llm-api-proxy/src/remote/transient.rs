// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What remote mode treats as a transient connection failure, and how long it
//! waits before repeating one (`specs/Remote-LLM-Proxy-Launch.md`
//! § "Transient connection failures", decision Q103, and § "Transient failures
//! while the agent runs", decision Q112).
//!
//! Two callers share these rules: `ah`'s launch, which repeats the calls it
//! makes before the agent starts within one budget for the whole launch
//! (`ah_cli::connect_retry`), and the device relay, which repeats its dial of
//! the remote proxy within a budget for each tunnel
//! ([`super::relay_dial`]). Both use the same schedule and the same
//! classification of I/O errors, and both say the same thing when they give
//! up ([`retry_note`]).

use std::io;
use std::time::Duration;

/// The delays between attempts: 250 ms, 500 ms, 1 s and 2 s, 3.75 s in all.
/// Short enough that a server or proxy that is really down is still refused
/// within a few seconds, long enough to ride out a busy resolver or a
/// listener being restarted.
pub const TRANSIENT_RETRY_SCHEDULE: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Whether an I/O failure is one that a peer which is briefly unavailable
/// causes: refused, reset, aborted, not connected, timed out, an unreachable
/// host or network, an address not available, a busy resource, or an
/// interrupted or would-block call; and, since decision Q115, a host that is
/// down and a file table that is full ([`is_transient_os_error`]).
pub fn is_transient_io(error: &io::Error) -> bool {
    use io::ErrorKind as K;
    matches!(
        error.kind(),
        K::ConnectionRefused
            | K::ConnectionReset
            | K::ConnectionAborted
            | K::NotConnected
            | K::TimedOut
            | K::HostUnreachable
            | K::NetworkUnreachable
            | K::AddrNotAvailable
            | K::ResourceBusy
            | K::WouldBlock
            | K::Interrupted
    ) || error.raw_os_error().is_some_and(is_transient_os_error)
}

/// The OS errors Rust's [`io::ErrorKind`] leaves `Uncategorized` that are
/// still passing (decision Q115): `EHOSTDOWN` (a host that does not answer
/// its neighbour discovery for a moment, seen on macOS while a route to the
/// proxy recovered), `ENFILE` (the system's file table is full) and `EMFILE`
/// (this process's descriptor limit is reached). A full table frees itself
/// as other connections close, so a later attempt can open its socket.
fn is_transient_os_error(code: i32) -> bool {
    #[cfg(unix)]
    {
        matches!(code, libc::EHOSTDOWN | libc::ENFILE | libc::EMFILE)
    }
    // Winsock's codes for the same conditions (`WSAEHOSTDOWN`, `WSAEMFILE`;
    // Windows has no system-wide file table error):
    // <https://learn.microsoft.com/en-us/windows/win32/winsock/windows-sockets-error-codes-2>.
    #[cfg(windows)]
    {
        matches!(code, 10064 | 10024)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = code;
        false
    }
}

/// The longest error text [`io_error_class`] keeps of an error that is not an
/// OS error (a resolver's own message).
const MAX_CLASS_CHARS: usize = 96;

/// A short name of an I/O failure for a refusal the user reads (decision
/// Q115): the OS's description and the symbolic error name, for example
/// `No route to host (EHOSTUNREACH)` or `Too many open files in system
/// (ENFILE)`; for an error that carries no OS code (a resolver's
/// "nodename nor servname provided"), its text cut to a few words. Never a
/// secret: an I/O error names a condition, not data.
pub fn io_error_class(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => {
            // `Display` of an OS error is `<description> (os error <code>)`.
            let text = error.to_string();
            let description =
                text.strip_suffix(&format!(" (os error {code})")).unwrap_or(&text).to_string();
            match errno_name(code) {
                Some(name) => format!("{description} ({name})"),
                None => format!("{description} (os error {code})"),
            }
        }
        None => {
            let text = error.to_string();
            // `getaddrinfo`'s failures all start with this prefix in std.
            let text = text.strip_prefix("failed to lookup address information: ").unwrap_or(&text);
            text.chars().take(MAX_CLASS_CHARS).collect()
        }
    }
}

/// The symbolic name of the OS errors a connection or a lookup meets.
fn errno_name(code: i32) -> Option<&'static str> {
    #[cfg(unix)]
    {
        let names: &[(i32, &str)] = &[
            (libc::ECONNREFUSED, "ECONNREFUSED"),
            (libc::ECONNRESET, "ECONNRESET"),
            (libc::ECONNABORTED, "ECONNABORTED"),
            (libc::ENOTCONN, "ENOTCONN"),
            (libc::ETIMEDOUT, "ETIMEDOUT"),
            (libc::EHOSTUNREACH, "EHOSTUNREACH"),
            (libc::EHOSTDOWN, "EHOSTDOWN"),
            (libc::ENETUNREACH, "ENETUNREACH"),
            (libc::ENETDOWN, "ENETDOWN"),
            (libc::EADDRNOTAVAIL, "EADDRNOTAVAIL"),
            (libc::EBUSY, "EBUSY"),
            (libc::EMFILE, "EMFILE"),
            (libc::ENFILE, "ENFILE"),
            (libc::ENOBUFS, "ENOBUFS"),
            (libc::EAGAIN, "EAGAIN"),
            (libc::EINTR, "EINTR"),
            (libc::EACCES, "EACCES"),
            (libc::EPERM, "EPERM"),
        ];
        names.iter().find(|(known, _)| *known == code).map(|(_, name)| *name)
    }
    #[cfg(not(unix))]
    {
        let _ = code;
        None
    }
}

/// A clause for an error message: empty when the call was not repeated, else
/// how often it was and over how long, for example
/// ` (retried 4 times over 3.75 s as a transient connection failure)`.
pub fn retry_note(retries: u32, waited: Duration) -> String {
    match retries {
        0 => String::new(),
        retries => format!(
            " (retried {retries} time{} over {:.2} s as a transient connection failure)",
            if retries == 1 { "" } else { "s" },
            waited.as_secs_f64()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_is_a_few_seconds() {
        let total: Duration = TRANSIENT_RETRY_SCHEDULE.iter().sum();
        assert_eq!(total, Duration::from_millis(3750));
    }

    #[test]
    fn note_names_the_retries_only_when_there_were_some() {
        assert_eq!(retry_note(0, Duration::ZERO), "");
        assert_eq!(
            retry_note(1, Duration::from_millis(250)),
            " (retried 1 time over 0.25 s as a transient connection failure)"
        );
        assert_eq!(
            retry_note(4, Duration::from_millis(3750)),
            " (retried 4 times over 3.75 s as a transient connection failure)"
        );
    }

    #[test]
    fn transient_io_kinds() {
        for kind in [
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::HostUnreachable,
            io::ErrorKind::NetworkUnreachable,
        ] {
            assert!(is_transient_io(&io::Error::from(kind)), "{kind:?}");
        }
        for kind in [
            io::ErrorKind::InvalidData,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidInput,
        ] {
            assert!(!is_transient_io(&io::Error::from(kind)), "{kind:?}");
        }
        // The resolver's `EBUSY` for a `.local` name.
        assert!(is_transient_io(&io::Error::from_raw_os_error(16)));
    }

    /// Decision Q115: a host that is down and a full file table are passing,
    /// although Rust leaves them `Uncategorized`.
    #[cfg(unix)]
    #[test]
    fn host_down_and_a_full_file_table_are_transient() {
        for code in [libc::EHOSTDOWN, libc::ENFILE, libc::EMFILE] {
            let error = io::Error::from_raw_os_error(code);
            assert!(is_transient_io(&error), "{error}");
        }
        assert!(!is_transient_io(&io::Error::from_raw_os_error(
            libc::EACCES
        )));
    }

    #[cfg(unix)]
    #[test]
    fn an_error_class_names_the_condition_and_the_errno() {
        let class = io_error_class(&io::Error::from_raw_os_error(libc::EHOSTUNREACH));
        assert!(class.ends_with(" (EHOSTUNREACH)"), "{class}");
        assert!(!class.contains("os error"), "{class}");
        let class = io_error_class(&io::Error::from_raw_os_error(libc::ENFILE));
        assert!(class.ends_with(" (ENFILE)"), "{class}");
        // An error with no OS code keeps its text, cut short.
        let resolver = io::Error::other(format!(
            "failed to lookup address information: nodename nor servname provided{}",
            " or not known".repeat(20)
        ));
        let class = io_error_class(&resolver);
        assert!(
            class.starts_with("nodename nor servname provided"),
            "{class}"
        );
        assert_eq!(class.chars().count(), MAX_CLASS_CHARS);
    }
}
