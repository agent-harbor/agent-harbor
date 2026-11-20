// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator-initiated account switch
//! (`specs/REST-Service/API.md` § Switch Session Account;
//! `specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated switch
//! and ASTR-AREQ1; milestone M7 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`):
//!
//! - the REST types of `POST /api/v1/sessions/{id}/account-switch`
//!   ([`AccountSwitchRequest`], [`AccountSwitchResponse`], the `409` reasons
//!   [`AccountSwitchRefusalReason`] and the `400` body of an unknown strategy,
//!   [`UnknownStrategyBody`]);
//! - the carrier between the hub and the proxy that holds the session's
//!   capture session. The proxy holds no inbound channel from the hub, so the
//!   hub queues the switch for it and the proxy polls and answers with its
//!   service token, exactly as for the on-demand context breakdown
//!   ([`crate::LLM_PROXY_CONTEXT_REQUESTS_PATH`]): `GET`
//!   [`LLM_PROXY_SWITCH_REQUESTS_PATH`] hands out [`LlmProxySwitchRequests`]
//!   and `POST` [`llm_proxy_switch_answer_path`] takes an
//!   [`LlmProxySwitchAnswer`].

use serde::{Deserialize, Serialize};

/// The body of `POST /api/v1/sessions/{id}/account-switch`: the account to
/// switch to, or the automatic strategy that chooses it; never both, and
/// neither means the default strategy `balanced`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct AccountSwitchRequest {
    /// The account to move the session to (it must be one the session's
    /// policy permits and that is not limited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account: Option<String>,
    /// The automatic strategy that chooses the account: `balanced` (the
    /// default), `highest-limit` or `round-robin`; `auto` is accepted as an
    /// alias of `balanced`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
}

/// The `200` answer of a switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountSwitchResponse {
    /// The account the session was on.
    pub previous_account: String,
    /// The account the session's next request uses.
    pub account: String,
    /// The strategy that chose `account`, when the choice was automatic
    /// (`auto` is answered as `balanced`); absent for a named target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
}

/// Why a switch is refused with `409`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccountSwitchRefusalReason {
    /// The session was launched with a named account (`--account`).
    Pinned,
    /// The policy permits no alternate account that is not limited.
    NoAlternate,
    /// The named target is not permitted by the session's policy, is limited,
    /// is not an account of the proxy host, or is the session's own account.
    TargetNotPermitted,
}

impl AccountSwitchRefusalReason {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::NoAlternate => "no_alternate",
            Self::TargetNotPermitted => "target_not_permitted",
        }
    }
}

/// The `409` body of a refused switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountSwitchRefusal {
    /// Why.
    pub reason: AccountSwitchRefusalReason,
    /// The reason in words, for a person (the session stays on its account).
    pub message: String,
}

/// The `400` body of a switch that names a strategy the proxy host does not
/// serve (`error` is `unknown_strategy`), or both a target and a strategy
/// (`error` is `target_and_strategy`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UnknownStrategyBody {
    /// `unknown_strategy` or `target_and_strategy`.
    pub error: String,
    /// In words.
    pub message: String,
    /// The strategy names the proxy host serves (`balanced`,
    /// `highest-limit`, `round-robin`).
    pub strategies: Vec<String>,
}

/// The path a proxy polls for the hub's queued switches (`GET`, service token
/// with the `llm-usage:write` scope, `?wait=<seconds, 0..30>`), and answers
/// each on [`llm_proxy_switch_answer_path`].
pub const LLM_PROXY_SWITCH_REQUESTS_PATH: &str = "/api/v1/llm-proxy/switch-requests";

/// The most switches one poll returns.
pub const LLM_PROXY_SWITCH_REQUESTS_MAX: usize = 8;

/// The path a proxy answers switch `id` on (`POST`, the same token).
pub fn llm_proxy_switch_answer_path(id: &str) -> String {
    format!("{LLM_PROXY_SWITCH_REQUESTS_PATH}/{id}")
}

/// One switch the hub hands a polling proxy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxySwitchRequest {
    /// The ask's id, which the answer names.
    pub id: String,
    /// The Agent Harbor session.
    pub ah_session_id: String,
    /// The capture session the proxy holds the binding under (the one its
    /// usage items named for the session).
    pub capture_session_id: String,
    /// The account to switch to; absent for an automatic choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account: Option<String>,
    /// The strategy that chooses the account, canonical (`balanced`,
    /// `highest-limit`, `round-robin`); absent for a named target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// When the ask expires (Unix ms, the hub's clock); the proxy does not
    /// perform it after it.
    pub deadline_ms: u64,
}

/// The answer to [`LLM_PROXY_SWITCH_REQUESTS_PATH`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LlmProxySwitchRequests {
    /// At most [`LLM_PROXY_SWITCH_REQUESTS_MAX`] switches; empty when the wait
    /// elapsed with none.
    pub requests: Vec<LlmProxySwitchRequest>,
}

/// A switch that was performed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxySwitched {
    /// The account the session was on.
    pub previous_account: String,
    /// The account its next request uses.
    pub account: String,
    /// The account's upstream provider, when known (for the recorded event).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// A switch the proxy did not perform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxySwitchError {
    /// `pinned`, `no_alternate`, `target_not_permitted` (the `409` reasons),
    /// `unknown_strategy` (the host serves no such strategy) or
    /// `session_unknown` (the proxy holds no such capture session); another
    /// value is a holder error.
    pub code: String,
    /// The strategy names the host serves (`unknown_strategy`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strategies: Vec<String>,
}

/// The body of `POST /api/v1/llm-proxy/switch-requests/{id}`: a result or an
/// error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct LlmProxySwitchAnswer {
    /// The switch that was performed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<LlmProxySwitched>,
    /// Why it was not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<LlmProxySwitchError>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_refuses_unknown_fields_and_reads_both_keys_optionally() {
        let empty: AccountSwitchRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, AccountSwitchRequest::default());
        let named: AccountSwitchRequest =
            serde_json::from_str(r#"{"target_account":"work"}"#).unwrap();
        assert_eq!(named.target_account.as_deref(), Some("work"));
        assert!(serde_json::from_str::<AccountSwitchRequest>(r#"{"targetAccount":"x"}"#).is_err());
    }

    #[test]
    fn the_response_names_the_strategy_only_for_an_automatic_choice() {
        let named = AccountSwitchResponse {
            previous_account: "a".into(),
            account: "b".into(),
            strategy: None,
        };
        assert_eq!(
            serde_json::to_value(&named).unwrap(),
            serde_json::json!({"previous_account": "a", "account": "b"})
        );
        let automatic = AccountSwitchResponse {
            strategy: Some("balanced".into()),
            ..named
        };
        assert_eq!(
            serde_json::to_value(&automatic).unwrap()["strategy"],
            "balanced"
        );
    }

    #[test]
    fn the_refusal_reasons_have_the_specified_spellings() {
        for (reason, text) in [
            (AccountSwitchRefusalReason::Pinned, "pinned"),
            (AccountSwitchRefusalReason::NoAlternate, "no_alternate"),
            (
                AccountSwitchRefusalReason::TargetNotPermitted,
                "target_not_permitted",
            ),
        ] {
            assert_eq!(reason.as_str(), text);
            assert_eq!(serde_json::to_value(reason).unwrap(), text);
        }
    }
}
