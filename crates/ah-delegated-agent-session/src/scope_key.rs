// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scope-key derivation per the agent's `session_scope`.
//!
//! Per the Phase F spec §"Session lifecycle" step 3:
//!
//! - `Thread`  : `thread:<channel>:<install>:<thread_id>`
//! - `Burst`   : `burst:<channel>:<install>:<author>`
//! - `Single`  : `single:<delivery_id>`
//!
//! For `Thread`, when no thread id is available on the inbound (some
//! adapters do not surface threading) we fall back to the delivery id
//! so each inbound still gets a session even on threadless networks.

use ah_domain_types::delegated_agent::{DelegatedAgent, SessionScope};

/// Inputs to [`compute_scope_key`].
#[derive(Debug, Clone)]
pub struct ScopeKeyInputs<'a> {
    /// Type of the adapter the inbound arrived through (the
    /// channel_type tag of the AMPA install, e.g. `"mastodon"`,
    /// `"slack"`, `"discord"`).  Threaded into the key so the same
    /// thread id on different networks does not collide.
    pub channel_type: &'a str,
    /// AMPA `install_id` the inbound originated from.
    pub install_id: &'a str,
    /// Author handle / user id from the inbound.  Required for
    /// `Burst` keying.
    pub author: &'a str,
    /// Adapter-provided thread id, if any.  Required for `Thread`
    /// keying; when `None`, the implementation falls back to
    /// `delivery_id` so each inbound still keys deterministically.
    pub thread_id: Option<&'a str>,
    /// Adapter-provided delivery id.  Required for `Single`.
    pub delivery_id: &'a str,
}

/// Compute the scope key for an inbound according to the agent's
/// `session_scope`.  The returned value is stable: same inputs ->
/// same key.
pub fn compute_scope_key(agent: &DelegatedAgent, inputs: ScopeKeyInputs<'_>) -> String {
    match agent.session_scope {
        SessionScope::Thread => {
            let thread = inputs.thread_id.unwrap_or(inputs.delivery_id);
            format!(
                "thread:{channel}:{install}:{thread}",
                channel = inputs.channel_type,
                install = inputs.install_id,
                thread = thread,
            )
        }
        SessionScope::Burst => format!(
            "burst:{channel}:{install}:{author}",
            channel = inputs.channel_type,
            install = inputs.install_id,
            author = inputs.author,
        ),
        SessionScope::Single => format!("single:{}", inputs.delivery_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample_agent_with_scope;
    use ah_domain_types::delegated_agent::SessionScope;

    fn inputs() -> ScopeKeyInputs<'static> {
        ScopeKeyInputs {
            channel_type: "mastodon",
            install_id: "install-1",
            author: "@alice",
            thread_id: Some("th-99"),
            delivery_id: "del-42",
        }
    }

    #[test]
    fn scope_key_thread_uses_thread_id() {
        let agent = sample_agent_with_scope(SessionScope::Thread);
        let key = compute_scope_key(&agent, inputs());
        assert_eq!(key, "thread:mastodon:install-1:th-99");
    }

    #[test]
    fn scope_key_thread_falls_back_to_delivery_id_when_no_thread() {
        let agent = sample_agent_with_scope(SessionScope::Thread);
        let mut i = inputs();
        i.thread_id = None;
        let key = compute_scope_key(&agent, i);
        assert_eq!(key, "thread:mastodon:install-1:del-42");
    }

    #[test]
    fn scope_key_burst_uses_author() {
        let agent = sample_agent_with_scope(SessionScope::Burst);
        let key = compute_scope_key(&agent, inputs());
        assert_eq!(key, "burst:mastodon:install-1:@alice");
    }

    #[test]
    fn scope_key_single_uses_delivery_id() {
        let agent = sample_agent_with_scope(SessionScope::Single);
        let key = compute_scope_key(&agent, inputs());
        assert_eq!(key, "single:del-42");
    }

    #[test]
    fn scope_key_thread_is_stable_across_calls() {
        let agent = sample_agent_with_scope(SessionScope::Thread);
        let a = compute_scope_key(&agent, inputs());
        let b = compute_scope_key(&agent, inputs());
        assert_eq!(a, b);
    }
}
