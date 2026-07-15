// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah agent request-domain` client: resolve the ONE broker socket from
//! `AH_SUDO_SOCKET`, send a [`RequestKind::Domain`], and BLOCK until a human
//! decides.
//!
//! Since EG2a the domain vertical shares the sudo broker's socket (there is no
//! separate `AH_NET_REQUEST_SOCKET`). Per the design
//! (`specs/Public/Sandboxing/Egress-Broker.md`), this GRANTS egress rather than
//! performing the connection: on approval it exits `0` and the agent **retries
//! the connection itself** (the resolver now resolves the host and the nft set
//! admits its IPs). On denial it exits non-zero.

use std::os::unix::net::UnixStream;

use ah_sudo_broker::{
    DomainRequest, RequestKind, SOCKET_ENV, recv_response, send_request_with_fds,
};

/// Structured outcome of an `ah agent request-domain` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantResult {
    /// Whether the broker granted egress to the domain.
    pub granted: bool,
    /// Process exit status the CLI should propagate (0 on grant, non-zero else).
    pub status: i32,
    /// Human-readable message: the grant note, or the denial/error reason.
    pub message: String,
}

impl GrantResult {
    fn error(message: impl Into<String>) -> Self {
        Self {
            granted: false,
            status: 1,
            message: message.into(),
        }
    }
}

/// Send a `request-domain` request to the broker and BLOCK until the user
/// decides. `host` is the domain the agent wants egress to; `reason` is the
/// human-facing justification surfaced in the approval prompt; `cwd` is the
/// requesting working directory (defaults to the current dir).
///
/// Fails closed (non-zero, `granted == false`) when the broker socket is unset
/// or unreachable — the agent stays blocked from a host it was not granted.
pub fn request_domain(host: &str, reason: &str, cwd: Option<&str>) -> GrantResult {
    let socket = match std::env::var(SOCKET_ENV) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            return GrantResult::error(format!(
                "{SOCKET_ENV} is not set; the request broker is not armed for this session"
            ));
        }
    };

    let host = host.trim();
    if host.is_empty() {
        return GrantResult::error("--host must be a non-empty hostname");
    }

    let cwd = cwd
        .map(|c| c.to_string())
        .or_else(|| std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_default();

    let request = RequestKind::Domain(DomainRequest {
        host: host.to_string(),
        reason: reason.to_string(),
        cwd,
    });

    let stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(e) => return GrantResult::error(format!("request broker unavailable: {e}")),
    };

    // Domain requests pass NO file descriptors (they grant egress, never run a
    // command), so send with an empty FD set.
    if let Err(e) = send_request_with_fds(&stream, &request, &[]) {
        return GrantResult::error(format!("request broker request failed: {e}"));
    }

    let mut stream = stream;
    let response = match recv_response(&mut stream) {
        Ok(r) => r,
        Err(e) => return GrantResult::error(format!("request broker did not respond: {e}")),
    };

    let granted = response.granted.unwrap_or(response.status == 0);
    GrantResult {
        granted,
        status: if granted {
            0
        } else if response.status == 0 {
            1
        } else {
            response.status
        },
        message: response.error.unwrap_or_else(|| {
            if granted {
                "granted".to_string()
            } else {
                "denied".to_string()
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_socket_denies_nonzero() {
        let prev = std::env::var(SOCKET_ENV).ok();
        std::env::remove_var(SOCKET_ENV);
        let result = request_domain("api.example.com", "diagnostics", None);
        assert!(!result.granted);
        assert_ne!(result.status, 0);
        if let Some(v) = prev {
            std::env::set_var(SOCKET_ENV, v);
        }
    }
}
