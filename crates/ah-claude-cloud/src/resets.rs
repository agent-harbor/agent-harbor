// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude's banked resets on the wire (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Design: banked resets (CLD-M10, CLD-M11)"; CLD-AREQ17).
//!
//! Two calls, read from the Claude Code 2.1.322 bundle (not yet called live;
//! the live checks `live_usage_request_variants_compared` and
//! `live_first_claim` confirm them):
//!
//! * **Reading the grants**: `GET /api/oauth/usage?cedar_ember=1&skip_spend=1`
//!   (or `?at_wall=1&skip_spend=1` at a limit), with the full login's token
//!   and `anthropic-beta: oauth-2025-04-20`. The body is the account-limits
//!   usage body, whose `cedar_ember` member
//!   `ah_account_limits::parse_anthropic_limit_resets` reads. A login without
//!   `user:profile` is not called (Claude Code answers `no_profile_scope`).
//! * **Claiming a reset**: `POST /api/organizations/<org>/reset_rate_limits`
//!   with `{"program": "cedar_ember", "grant_id", "request_id"}` (25 s
//!   timeout). The bundle refuses a grant id outside `^[a-z0-9_-]{1,40}$`
//!   and a request id outside `^[A-Za-z0-9_-]{1,64}$`, and so does
//!   [`ResetClaimRequest::new`]. The answer's `result` is one of `reset`,
//!   `already_used`, `not_limited`, `cooldown`, `ineligible`,
//!   `unavailable`, with `reason`, `resets_left`, `cleared`,
//!   `weekly_resets_at` and `cooldown_until`.
//!
//! The claim is never sent from here on its own: the claim state machine of
//! `ah_credentials::claude_reset_claim` persists the request id first and
//! calls [`crate::CloudClient::reset_rate_limits`] through its transport.

use serde_json::Value;

use crate::watch::epoch_ms;

/// Epoch milliseconds of a time given as RFC 3339 or as epoch seconds or
/// milliseconds.
fn time_ms(value: &Value) -> Option<i64> {
    epoch_ms(value).or_else(|| {
        value
            .as_str()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.timestamp_millis())
    })
}

/// The program name of the grant program.
pub const PROGRAM: &str = "cedar_ember";
/// The `anthropic-beta` value of Claude Code's OAuth API calls.
pub const OAUTH_BETA: &str = "oauth-2025-04-20";
/// The scope `/api/oauth/usage` needs.
pub const PROFILE_SCOPE: &str = "user:profile";
/// The claim's timeout, as Claude Code 2.1.322 sets it.
pub const CLAIM_TIMEOUT_MS: u64 = 25_000;

/// Which `/api/oauth/usage` request to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageRead {
    /// `/api/oauth/usage` (the account-limits collector's request).
    Plain,
    /// `?cedar_ember=1&skip_spend=1`: the grants, at any time.
    CedarEmber,
    /// `?at_wall=1&skip_spend=1`: what Claude Code asks at a limit.
    AtWall,
}

impl UsageRead {
    /// The query string, without `?`; `None` for [`Self::Plain`].
    pub fn query(self) -> Option<&'static str> {
        match self {
            Self::Plain => None,
            Self::CedarEmber => Some("cedar_ember=1&skip_spend=1"),
            Self::AtWall => Some("at_wall=1&skip_spend=1"),
        }
    }

    /// The name `--read` takes and the reading's source records.
    pub fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::CedarEmber => "cedar_ember",
            Self::AtWall => "at_wall",
        }
    }

    /// The variant `name` names.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Plain, Self::CedarEmber, Self::AtWall]
            .into_iter()
            .find(|read| read.name() == name)
    }
}

/// Whether `id` is a grant id Claude Code would send.
pub fn is_grant_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Whether `id` is a request id Claude Code would send.
pub fn is_request_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// One claim's request. Built only through [`Self::new`], which validates
/// both ids, so an id is never interpolated or sent unchecked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetClaimRequest {
    organization_uuid: String,
    grant_id: String,
    request_id: String,
}

impl ResetClaimRequest {
    /// A request, or `None` when an id has the wrong shape.
    pub fn new(organization_uuid: &str, grant_id: &str, request_id: &str) -> Option<Self> {
        (crate::login::is_organization_uuid(organization_uuid)
            && is_grant_id(grant_id)
            && is_request_id(request_id))
        .then(|| Self {
            organization_uuid: organization_uuid.to_owned(),
            grant_id: grant_id.to_owned(),
            request_id: request_id.to_owned(),
        })
    }

    /// The organization.
    pub fn organization_uuid(&self) -> &str {
        &self.organization_uuid
    }

    /// The grant.
    pub fn grant_id(&self) -> &str {
        &self.grant_id
    }

    /// The claim's one id.
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// The JSON body.
    pub fn body(&self) -> Value {
        serde_json::json!({
            "program": PROGRAM,
            "grant_id": self.grant_id,
            "request_id": self.request_id,
        })
    }
}

/// The `result` of a claim's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimResult {
    /// The reset was spent and the windows cleared.
    Reset,
    /// The request id was already used: an earlier send with this id
    /// completed (the replay answer).
    AlreadyUsed,
    /// The account is not at a limit the grant clears; nothing spent.
    NotLimited,
    /// The program is cooling down; nothing spent.
    Cooldown,
    /// The account or grant is not eligible; nothing spent.
    Ineligible,
    /// The program is unavailable; nothing spent.
    Unavailable,
    /// A value the bundle does not know. Claude Code reads it as
    /// `unavailable`; the claim reads it as an unknown outcome and freezes
    /// the account, because it cannot say whether a reset was spent.
    Unrecognized(String),
}

impl ClaimResult {
    /// The wire name (`Unrecognized` gives `unrecognized`).
    pub fn as_str(&self) -> &str {
        match self {
            Self::Reset => "reset",
            Self::AlreadyUsed => "already_used",
            Self::NotLimited => "not_limited",
            Self::Cooldown => "cooldown",
            Self::Ineligible => "ineligible",
            Self::Unavailable => "unavailable",
            Self::Unrecognized(_) => "unrecognized",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "reset" => Self::Reset,
            "already_used" => Self::AlreadyUsed,
            "not_limited" => Self::NotLimited,
            "cooldown" => Self::Cooldown,
            "ineligible" => Self::Ineligible,
            "unavailable" => Self::Unavailable,
            other => Self::Unrecognized(other.chars().take(40).collect()),
        }
    }
}

/// A claim's answer, as far as it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimAnswer {
    /// `result`.
    pub result: ClaimResult,
    /// `reason`, cut to 64 characters of `[a-z0-9_]`.
    pub reason: Option<String>,
    /// `resets_left` after the claim.
    pub resets_left: Option<u32>,
    /// `cleared`: the windows the claim cleared (known names only).
    pub cleared: Vec<String>,
    /// `weekly_resets_at`, Unix milliseconds.
    pub weekly_resets_at_ms: Option<i64>,
    /// `cooldown_until`, Unix milliseconds.
    pub cooldown_until_ms: Option<i64>,
}

/// The windows a claim answer's `cleared` may name (Claude Code's list).
const KNOWN_WINDOWS: &[&str] = &[
    "five_hour",
    "seven_day",
    "seven_day_overage_included",
    "seven_day_opus",
    "seven_day_sonnet",
    "seven_day_cowork",
    "seven_day_omelette",
    "seven_day_oauth_apps",
];

impl ClaimAnswer {
    /// Read an answer body. `None` when it is not an object with a string
    /// `result` (the claim then treats the outcome as unknown).
    pub fn parse(body: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(body).ok()?;
        let result = ClaimResult::parse(value.get("result")?.as_str()?);
        let reason = value.get("reason").and_then(Value::as_str).map(|reason| {
            reason
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(64)
                .collect::<String>()
        });
        let resets_left = value
            .get("resets_left")
            .and_then(Value::as_u64)
            .and_then(|left| u32::try_from(left).ok());
        let cleared = value
            .get("cleared")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|name| KNOWN_WINDOWS.contains(name))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            result,
            reason,
            resets_left,
            cleared,
            weekly_resets_at_ms: value.get("weekly_resets_at").and_then(time_ms),
            cooldown_until_ms: value.get("cooldown_until").and_then(time_ms),
        })
    }
}

/// What one send of a claim came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimSend {
    /// A 2xx answer that reads.
    Answered(ClaimAnswer),
    /// The server refused the request (a 4xx other than 408 and 429, or a
    /// 401/403): nothing was spent. `status` and a short message.
    Refused {
        /// The HTTP status.
        status: u16,
        /// The server's message, token-free and cut short.
        message: String,
    },
    /// No answer that says what happened: a timeout, a transport error, a
    /// 408, 429 or 5xx, or a 2xx that does not read. The reset may or may
    /// not have been spent.
    Unknown {
        /// What happened, token-free.
        detail: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_follow_the_bundles_patterns() {
        assert!(is_grant_id("grant_01-abc"));
        assert!(!is_grant_id("Grant"));
        assert!(!is_grant_id(""));
        assert!(!is_grant_id(&"a".repeat(41)));
        assert!(!is_grant_id("a/b"));
        assert!(is_request_id("0b6c4e3a-1f2d-4c5b-9a8e-7d6c5b4a3f21"));
        assert!(!is_request_id("a b"));
        assert!(!is_request_id(&"a".repeat(65)));
        let org = "6f1c2b3a-4d5e-4f60-8a7b-9c0d1e2f3a4b";
        assert!(ResetClaimRequest::new(org, "g1", "r1").is_some());
        assert!(ResetClaimRequest::new("../x", "g1", "r1").is_none());
        assert!(ResetClaimRequest::new(org, "G1", "r1").is_none());
        assert_eq!(
            ResetClaimRequest::new(org, "g1", "r1").unwrap().body(),
            serde_json::json!({"program": "cedar_ember", "grant_id": "g1", "request_id": "r1"})
        );
    }

    #[test]
    fn answers_read_as_the_bundle_reads_them() {
        let answer = ClaimAnswer::parse(
            r#"{"result":"reset","resets_left":1,"cleared":["five_hour","made_up"],
                "weekly_resets_at":"2026-12-12T00:00:00Z","reason":"ok-ish!"}"#,
        )
        .expect("reads");
        assert_eq!(answer.result, ClaimResult::Reset);
        assert_eq!(answer.resets_left, Some(1));
        assert_eq!(answer.cleared, vec!["five_hour".to_owned()]);
        assert!(answer.weekly_resets_at_ms.is_some());
        assert_eq!(answer.reason.as_deref(), Some("okish"));
        assert_eq!(
            ClaimAnswer::parse(r#"{"result":"brand_new"}"#).unwrap().result,
            ClaimResult::Unrecognized("brand_new".into())
        );
        assert_eq!(ClaimAnswer::parse(r#"{"no":"result"}"#), None);
        assert_eq!(ClaimAnswer::parse("not json"), None);
    }
}
