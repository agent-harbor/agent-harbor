// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux: the separate-uid broker of spec § "Local custody: per-OS app
//! binding" option (a), and the Secret Service negative control.
//!
//! * [`broker`]: the custodian on a Unix socket.
//! * [`policy`]: who it serves (a pinned, root-owned `/nix/store` executable,
//!   untraced, under Yama).
//! * [`process`]: what `/proc` says about a peer, bound to its pidfd.
//! * [`sys`]: the system calls those rest on.
//! * [`secret_service`]: the Secret Service client the negative control runs.
//! * `tpm_decision` (the `tpm` feature): the TPM 2.0 backend of the decision
//!   service ([`crate::decision`], APR-AREQ14).
//!
//! (A user-namespace uid-split measurement is not written yet.)

pub mod broker;
pub mod daemon;
pub mod decision_client;
pub mod policy;
pub mod process;
pub mod secret_service;
pub mod sys;
#[cfg(tpm_backend)]
pub mod tpm_decision;

pub use broker::{Broker, BrokerError, Client, Outcome};
pub use policy::{PeerPolicy, PinnedExecutables, PolicyError};

/// Yama's `kernel.yama.ptrace_scope`: 0 (classic: any same-uid process may
/// attach), 1 (only an ancestor, or a process the target named with
/// `PR_SET_PTRACER`), 2 (only `CAP_SYS_PTRACE`), 3 (none). `None` when Yama is
/// not active.
pub fn yama_ptrace_scope() -> Option<u8> {
    parse_ptrace_scope(&std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").ok()?)
}

/// Parse the contents of `/proc/sys/kernel/yama/ptrace_scope`.
pub fn parse_ptrace_scope(text: &str) -> Option<u8> {
    text.trim().parse().ok().filter(|scope| *scope <= 3)
}

#[cfg(test)]
mod tests {
    use super::parse_ptrace_scope;

    #[test]
    fn ptrace_scope_values_parse() {
        assert_eq!(parse_ptrace_scope("1\n"), Some(1));
        assert_eq!(parse_ptrace_scope("0"), Some(0));
        assert_eq!(parse_ptrace_scope("3\n"), Some(3));
        assert_eq!(parse_ptrace_scope("4"), None);
        assert_eq!(parse_ptrace_scope(""), None);
    }
}
