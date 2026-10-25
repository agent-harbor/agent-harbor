// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM governance of agent reads, shared by every read path: the history
//! endpoints ([`super::ContentRead`]) and the endpoint brokers
//! ([`crate::endpoint_brokers`]) (`specs/Sensitive-Data-Sources.md`
//! § "Session availability", conditions 2 and 3, and the SDS7 and SDS10
//! "as implemented" sections).
//!
//! [`probe`] checks, without writing, that a session may receive a source's
//! content: the configuration offers the source to agents, and the session's
//! LLM account satisfies the source's governance and everything it already
//! read. [`record`] then adds the sources to the session's governing set
//! under the session row's lock, before any content is served; the row
//! refuses there too when the account changed in between.

use ah_config_types::data_sources::{AgentAccess, SourceAgentPolicy};
use ah_local_db::SessionStore;

/// Why a session may not receive a source's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GovernanceRefusal {
    /// The configuration does not offer the source to agents.
    NotOffered { source: String },
    /// The session's account (or its absence) is outside the source's
    /// governance or what the session already read.
    Disjoint(String),
    /// The session row could not be read or written.
    Unavailable(String),
}

impl GovernanceRefusal {
    /// The stable code the refusal is audited and reported under.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotOffered { .. } => "agent-access-never",
            Self::Disjoint(_) => ah_domain_types::DISJOINT_DATA_SOURCE_POLICY_CODE,
            Self::Unavailable(_) => "governance-unavailable",
        }
    }

    /// A message for the agent; never content.
    pub fn message(&self) -> String {
        match self {
            Self::NotOffered { source } => format!(
                "{source} is not offered to agent sessions (its agent-access is \"never\"); the \
                 user's configuration must set agent-access = \"granted\""
            ),
            Self::Disjoint(message) | Self::Unavailable(message) => message.clone(),
        }
    }
}

/// Check, without writing, that `session_id` may receive the content of
/// every source in `governance` (each with the agent policy its read is
/// judged by).
pub async fn probe(
    store: &SessionStore,
    session_id: &str,
    governance: &[(String, SourceAgentPolicy)],
) -> Result<(), GovernanceRefusal> {
    if let Some((source, _)) = governance
        .iter()
        .find(|(_, policy)| policy.agent_access != AgentAccess::Granted)
    {
        return Err(GovernanceRefusal::NotOffered {
            source: source.clone(),
        });
    }
    let affinity = store
        .account_affinity(session_id)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "could not read the session's governing set");
            GovernanceRefusal::Unavailable(
                "the session's LLM governance could not be checked, so the read was not served"
                    .to_string(),
            )
        })?
        .ok_or_else(|| {
            GovernanceRefusal::Unavailable(
                "the session has no durable record to govern, so the read was not served"
                    .to_string(),
            )
        })?;
    let mut probe = affinity;
    for (source, policy) in governance {
        probe
            .govern_data_source(policy.governance(source))
            .map_err(|disjoint| GovernanceRefusal::Disjoint(disjoint.to_string()))?;
    }
    Ok(())
}

/// Add every source in `governance` to the session's governing set, under
/// the row's lock. A failure to record refuses: content whose governance is
/// not recorded could later reach an account the source excludes.
pub async fn record(
    store: &SessionStore,
    session_id: &str,
    governance: &[(String, SourceAgentPolicy)],
) -> Result<(), GovernanceRefusal> {
    for (source, policy) in governance {
        match store.record_data_source_read(session_id, &policy.governance(source)).await {
            Ok(_) => {}
            Err(ah_local_db::Error::DataSourcePolicy(disjoint)) => {
                return Err(GovernanceRefusal::Disjoint(disjoint.to_string()));
            }
            Err(error) => {
                tracing::error!(error = %error, "could not record a data-source read in the session's governing set");
                return Err(GovernanceRefusal::Unavailable(
                    "the read could not be recorded in the session's governing set, so it was \
                     not served"
                        .to_string(),
                ));
            }
        }
    }
    Ok(())
}
