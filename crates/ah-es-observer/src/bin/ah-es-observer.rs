// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-es-observer` — the Tier-3 EndpointSecurity `AUTH_EXEC` observer daemon.
//!
//! Creates an ES client, subscribes to `ES_EVENT_TYPE_AUTH_EXEC`, and denies any
//! exec that is not on the shared command-trace allowlist (`AH_CMDTRACE_
//! ALLOWLIST_SOCKET`). Package + ad-hoc self-sign it with
//! `scripts/sign-es-observer.sh` (embeds
//! `com.apple.developer.endpoint-security.client`), run as root with Full Disk
//! Access on a SIP-disabled host. See the crate docs for the fail-safe model.

// This is a standalone daemon entry point (no tracing subscriber wired): its
// startup + fatal-error lines go to stderr via eprintln!, the standard channel
// for a bare CLI daemon.
#![allow(clippy::disallowed_methods)]

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    {
        eprintln!("ah-es-observer: starting Tier-3 EndpointSecurity AUTH_EXEC observer");
        match ah_es_observer::es::run() {
            // run() returns only on failure (SUCCESS blocks forever).
            Err(e) => {
                eprintln!("ah-es-observer: {e}");
                std::process::ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!(
            "ah-es-observer: the EndpointSecurity observer is macOS-only; \
             this build only carries the cross-platform authorize seam"
        );
        std::process::ExitCode::FAILURE
    }
}
