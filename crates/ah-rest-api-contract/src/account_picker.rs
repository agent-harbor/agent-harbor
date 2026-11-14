// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contract of the account picker's items
//! (`specs/REST-Service/API.md` § "Account Picker Items";
//! `specs/Credentials-Management.md` § "Account picker", ACCP-AREQ1;
//! milestone M13 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! `GET /api/v1/account-picker?agent=<agent>[&sessionId=<id>][&repo=<url>]`
//! answers what the picker lists, so the TUI and the WebUI show the same items
//! in the same order with the same reasons. Field names are camelCase.
//!
//! The figures are the account-limits data's (`headroom` and `resetsAtMs`
//! come from the account's binding window and are `null` when the account has
//! no reading); this contract has no field for a guess. Like the account
//! limits contract, it has no field for a secret.

use serde::{Deserialize, Serialize};

/// Query of `GET /api/v1/account-picker`. Unknown fields are ignored: clients
/// append routing hints (the selected team) to every URL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams, utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountPickerQuery {
    /// The agent type whose accounts are listed (`claude`, `codex`, …).
    /// Required: the server answers `400` without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The session being switched: the repository LLM policy that applies is
    /// the session's, `current` marks its account and `pinned` says whether it
    /// was launched with a named account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// For a launch with no session yet: the repository whose LLM policy
    /// applies. With neither this nor `sessionId`, only the agent's own limits
    /// and status count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// One automatic-selection strategy the serving component offers
/// (ASTR-AREQ1 of `specs/Remote-LLM-Proxy-Account-Selection.md`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountPickerStrategy {
    /// The name requests carry (`balanced`, `highest-limit`, `round-robin`).
    pub name: String,
    /// The title the picker shows (`Balanced (default)`).
    pub title: String,
    /// One line saying what the strategy does.
    pub description: String,
    /// Whether this is the default strategy (`balanced`).
    pub default: bool,
}

/// The binding window of an account: the one with the least remaining share.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountPickerHeadroom {
    /// The window (`5h`, `weekly`, `daily`, `monthly`).
    pub window: String,
    /// The remaining share of the window, 0 to 1.
    pub remaining_fraction: f64,
}

/// Why an account cannot be chosen (`disabled.reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum AccountPickerDisabledReason {
    /// A window is at its limit; `untilMs` is its reset.
    Limited,
    /// The repository LLM policy does not permit the account.
    Policy,
    /// It is the session's account now.
    Current,
    /// Signed out, inactive or encrypted; `message` says which.
    Unavailable,
}

/// The reason an account is listed but cannot be chosen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountPickerDisabled {
    /// The kind of reason.
    pub reason: AccountPickerDisabledReason,
    /// The reason in words, as a client shows it (`5-hour limit, resets in 12m`).
    pub message: String,
    /// For `limited`: when the limit resets (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
}

/// One account of the agent, as the picker lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountPickerAccount {
    /// The registry name.
    pub account: String,
    /// The plan as the account limits data states it; `null` when it states
    /// none.
    pub plan: Option<String>,
    /// What kind of credential the account holds (`subscription`, `api_key`,
    /// `issued_token`); `null` when the facts state none.
    pub auth_mode: Option<String>,
    /// Whether it is the session's account now (`sessionId` only).
    pub current: bool,
    /// The binding window and its remaining share; `null` with no reading.
    pub headroom: Option<AccountPickerHeadroom>,
    /// When the binding window resets (Unix milliseconds); `null` when
    /// unknown.
    pub resets_at_ms: Option<i64>,
    /// `null` for an account the operator can choose.
    pub disabled: Option<AccountPickerDisabled>,
}

/// The answer of `GET /api/v1/account-picker`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AccountPickerItems {
    /// The agent the items are for.
    pub agent: String,
    /// Whether the session (`sessionId`) was launched with a named account;
    /// `false` without a session.
    pub pinned: bool,
    /// The strategies the serving component offers, the default first, then
    /// `highest-limit` and `round-robin`.
    pub strategies: Vec<AccountPickerStrategy>,
    /// Every account of the agent the caller may see, in the order of the
    /// account limits page.
    pub accounts: Vec<AccountPickerAccount>,
}

/// A span the way the picker says it, in its two coarsest units: `<1m`,
/// `12m`, `1h 5m`, `2d 3h`. The server words a limited account's reason with
/// it (`5-hour limit, resets in 12m`) and the clients word the reset beside an
/// account's headroom, so both say the same thing. A span that is not ahead
/// (the reset has passed) is `<1m`.
pub fn format_span_ms(remaining_ms: i64) -> String {
    let minutes = remaining_ms.max(0) / 60_000;
    match minutes {
        0 => "<1m".to_string(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => match minutes % 60 {
            0 => format!("{}h", minutes / 60),
            rest => format!("{}h {rest}m", minutes / 60),
        },
        _ => match (minutes / 60) % 24 {
            0 => format!("{}d", minutes / 1440),
            hours => format!("{}d {hours}h", minutes / 1440),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::format_span_ms;

    #[test]
    fn spans_are_said_in_the_coarsest_two_units() {
        assert_eq!(format_span_ms(-5), "<1m");
        assert_eq!(format_span_ms(59_999), "<1m");
        assert_eq!(format_span_ms(12 * 60_000), "12m");
        assert_eq!(format_span_ms(60 * 60_000), "1h");
        assert_eq!(format_span_ms(65 * 60_000), "1h 5m");
        assert_eq!(format_span_ms(24 * 60 * 60_000), "1d");
        assert_eq!(format_span_ms((2 * 24 + 3) * 60 * 60_000), "2d 3h");
    }
}
