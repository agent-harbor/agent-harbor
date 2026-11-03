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
/// interrupted or would-block call.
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
    )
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
}
