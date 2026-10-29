// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agents' own usage screens (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 3, active: the agents' own usage screens";
//! milestone AL19).
//!
//! The agent-screen collector (`ah-cli`'s `AgentScreenCollector`) starts an
//! agent headless on an account's stored credential, opens the agent's usage
//! screen, and hands what it read to this module. Everything here is pure:
//!
//! * [`ScreenRoute`]: the routes of the drivers table. A **structured route**
//!   reads an answer the agent prints for a program (`claude -p /usage`, the
//!   Codex app server's `account/rateLimits/read`); a **screen route** reads
//!   the terminal emulator's text grid of the agent's TUI (Claude Code
//!   `/usage`, Codex `/status`, Gemini CLI `/model`).
//! * [`read_screen`]: reads one route's input through that route's declared
//!   variants ([`crate::variants`]): exactly one known layout must match, and
//!   it must parse in full, or the result is a [`VariantError`] (the
//!   collector's `Drift`) and no window. A sign-in screen is a variant of its
//!   own and reads as [`ScreenState::SignedOut`].
//! * [`collection_allow_list`]: the per-agent allow-list of non-inference
//!   requests the capture proxy forwards in collection mode
//!   (`llm-api-proxy raw-tls-mitm-launch --collection-mode <agent>`). It is
//!   default-deny: everything not listed, inference included, is answered
//!   locally and never reaches the provider. Shared by the proxy and the
//!   collector.
//!
//! **Privacy.** A screen can show the account's email, organization or
//! project. The parsers keep only the window fields (kind, scope, a fixed
//! label, the used share and the reset time) and, for Codex, the plan
//! spelling the agent reports; nothing else leaves this module, and no error
//! holds screen text ([`VariantError`] carries identifiers only).
//!
//! **Time.** The screens print reset times in the agent process's local time,
//! mostly without a year. The collector starts every agent with `TZ=UTC`, and
//! hands the parser the clock it captured the screen with ([`ScreenClock`]):
//! a screen time is read in that offset, and a missing year or date is the
//! next occurrence after the capture.

mod allow_list;
pub(crate) mod claude;
mod codex;
mod gemini;
pub(crate) mod text;

use ah_domain_types::AgentSoftware;

use crate::headers::ObservedAccount;
use crate::headers::status_from_used_percent;
use crate::model::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowValues,
};
use crate::variants::{Variant, VariantError, read_variant};

pub use allow_list::{
    AllowedRequest, CLAUDE_CODE_ALLOW_LIST, CODEX_ALLOW_LIST, CODEX_LUNA_RESERVE_HEADER,
    GEMINI_CLI_ALLOW_LIST, PASSIVE_READ_OPT_IN_HEADERS, collection_allow_list, collection_allows,
    is_passive_read_opt_in, request_path_template,
};

/// The largest used share a screen may state. Above it the reading is taken
/// as a change of scale (`out_of_range`).
pub const SCREEN_USED_PERCENT_MAX: f64 = 150.0;

/// One usage surface of an agent (the breakage registry's surface ids).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScreenSurface {
    /// Claude Code's `/usage`.
    ClaudeCodeUsage,
    /// Codex's `/status` (and the app server's rate-limit read).
    CodexStatus,
    /// Gemini CLI's quota rows (`/stats` refreshes them; the rows are on
    /// `/model` in the studied version).
    GeminiCliStats,
}

impl ScreenSurface {
    /// Every surface.
    pub const ALL: &'static [ScreenSurface] = &[
        ScreenSurface::ClaudeCodeUsage,
        ScreenSurface::CodexStatus,
        ScreenSurface::GeminiCliStats,
    ];

    /// The surface id (`ah_breakage_report::registry`), also the `surface`
    /// of a `CollectError::Drift`.
    pub fn id(self) -> &'static str {
        match self {
            ScreenSurface::ClaudeCodeUsage => "anthropic.claude_code_usage",
            ScreenSurface::CodexStatus => "openai_chatgpt.codex_status",
            ScreenSurface::GeminiCliStats => "google_code_assist.gemini_cli_stats",
        }
    }

    /// The agent whose screen it is.
    pub fn agent(self) -> AgentSoftware {
        match self {
            ScreenSurface::ClaudeCodeUsage => AgentSoftware::Claude,
            ScreenSurface::CodexStatus => AgentSoftware::Codex,
            ScreenSurface::GeminiCliStats => AgentSoftware::Gemini,
        }
    }

    /// Whose limits the screen shows.
    pub fn limit_provider(self) -> LimitProvider {
        match self {
            ScreenSurface::ClaudeCodeUsage => LimitProvider::Anthropic,
            ScreenSurface::CodexStatus => LimitProvider::OpenAiChatgpt,
            ScreenSurface::GeminiCliStats => LimitProvider::GoogleCodeAssist,
        }
    }

    /// The surface of `agent`, if it has one.
    pub fn for_agent(agent: AgentSoftware) -> Option<ScreenSurface> {
        ScreenSurface::ALL.iter().copied().find(|surface| surface.agent() == agent)
    }

    /// The surface's routes, preferred first (the drivers table: the
    /// structured route where the agent has one, then the screen).
    pub fn routes(self) -> &'static [ScreenRoute] {
        match self {
            ScreenSurface::ClaudeCodeUsage => &[
                ScreenRoute::ClaudePrintUsage,
                ScreenRoute::ClaudeUsageScreen,
            ],
            ScreenSurface::CodexStatus => {
                &[ScreenRoute::CodexAppServer, ScreenRoute::CodexStatusScreen]
            }
            ScreenSurface::GeminiCliStats => &[ScreenRoute::GeminiModelScreen],
        }
    }
}

/// One way of reading a surface (spec § Rank 3, active, "Drivers").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScreenRoute {
    /// `claude -p /usage`: the non-interactive `usage` command (a `local`
    /// command with `supportsNonInteractive`, so it answers without a model
    /// turn) prints plain text lines.
    ClaudePrintUsage,
    /// `/usage` in Claude Code's interactive TUI.
    ClaudeUsageScreen,
    /// `codex app-server`, JSON-RPC `account/rateLimits/read`.
    CodexAppServer,
    /// `/status` in Codex's TUI.
    CodexStatusScreen,
    /// `/model` in Gemini CLI's TUI, whose "Model usage" block lists the
    /// quota rows `/model` refreshes before it opens.
    GeminiModelScreen,
}

impl ScreenRoute {
    /// Every route.
    pub const ALL: &'static [ScreenRoute] = &[
        ScreenRoute::ClaudePrintUsage,
        ScreenRoute::ClaudeUsageScreen,
        ScreenRoute::CodexAppServer,
        ScreenRoute::CodexStatusScreen,
        ScreenRoute::GeminiModelScreen,
    ];

    /// The surface it reads.
    pub fn surface(self) -> ScreenSurface {
        match self {
            ScreenRoute::ClaudePrintUsage | ScreenRoute::ClaudeUsageScreen => {
                ScreenSurface::ClaudeCodeUsage
            }
            ScreenRoute::CodexAppServer | ScreenRoute::CodexStatusScreen => {
                ScreenSurface::CodexStatus
            }
            ScreenRoute::GeminiModelScreen => ScreenSurface::GeminiCliStats,
        }
    }

    /// Whether it reads a structured answer rather than a TUI grid.
    pub fn is_structured(self) -> bool {
        matches!(
            self,
            ScreenRoute::ClaudePrintUsage | ScreenRoute::CodexAppServer
        )
    }

    /// The observations' `source_detail`: which screen was read.
    pub fn source_detail(self) -> &'static str {
        match self {
            ScreenRoute::ClaudePrintUsage => "claude-code -p /usage",
            ScreenRoute::ClaudeUsageScreen => "claude-code /usage",
            ScreenRoute::CodexAppServer => "codex app-server account/rateLimits/read",
            ScreenRoute::CodexStatusScreen => "codex /status",
            ScreenRoute::GeminiModelScreen => "gemini-cli /model",
        }
    }

    /// The route's declared variants (spec § Variant recognition, rule 1).
    pub fn variants(self) -> &'static [Variant<ScreenInput, ScreenState>] {
        match self {
            ScreenRoute::ClaudePrintUsage => claude::PRINT_VARIANTS,
            ScreenRoute::ClaudeUsageScreen => claude::SCREEN_VARIANTS,
            ScreenRoute::CodexAppServer => codex::APP_SERVER_VARIANTS,
            ScreenRoute::CodexStatusScreen => codex::SCREEN_VARIANTS,
            ScreenRoute::GeminiModelScreen => gemini::SCREEN_VARIANTS,
        }
    }
}

/// The clock and time zone a screen was captured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenClock {
    /// The capture time, Unix milliseconds.
    pub now_ms: i64,
    /// The agent process's UTC offset in minutes (0 under `TZ=UTC`, which
    /// the collector always sets).
    pub utc_offset_minutes: i32,
    /// The zone name the agent prints beside a time for that offset (Claude
    /// Code appends its IANA zone). `None`: only the UTC spellings are
    /// accepted, and only at offset 0.
    pub zone_name: Option<String>,
}

impl ScreenClock {
    /// A UTC clock at `now_ms` (what the collector captures with).
    pub fn utc(now_ms: i64) -> Self {
        Self {
            now_ms,
            utc_offset_minutes: 0,
            zone_name: None,
        }
    }

    /// Whether `name` is the zone this clock reads times in.
    pub(crate) fn names_zone(&self, name: &str) -> bool {
        match &self.zone_name {
            Some(zone) => zone == name,
            None => self.utc_offset_minutes == 0 && text::is_utc_zone_name(name),
        }
    }
}

/// What a route read: the agent's answer or the emulator's text grid, and
/// the clock it was captured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenInput {
    /// The text (rows separated by `\n`; for a structured route, the answer).
    pub text: String,
    /// The capture clock.
    pub clock: ScreenClock,
}

impl ScreenInput {
    /// An input of `text` captured with `clock`.
    pub fn new(text: impl Into<String>, clock: ScreenClock) -> Self {
        Self {
            text: text.into(),
            clock,
        }
    }

    /// The lines with surrounding box-drawing borders and blanks trimmed.
    pub(crate) fn lines(&self) -> Vec<&str> {
        self.text.lines().map(text::trim_frame).collect()
    }
}

/// One window a screen showed.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenWindow {
    /// The window's period.
    pub window_kind: WindowKind,
    /// `""` for the account-wide window.
    pub scope: String,
    /// The screen's fixed label for the window (never free text of the
    /// account).
    pub label: Option<String>,
    /// Used share, 0-100 (above while exceeded).
    pub used_percent: f64,
    /// When it resets, Unix milliseconds.
    pub reset_at_ms: Option<i64>,
    /// Whether the reset was a time (absolute) or a "resets in" duration.
    pub reset_basis: ResetBasis,
    /// The window's length in seconds, when the screen states it.
    pub window_seconds: Option<i64>,
}

impl ScreenWindow {
    /// The observation of this window for `account`, read by `route` on
    /// `device_id` at `observed_at_ms`: `source = agent_output`, with the
    /// route as `source_detail`.
    pub fn into_observation(
        self,
        account: &ObservedAccount,
        device_id: &str,
        observed_at_ms: i64,
        route: ScreenRoute,
    ) -> WindowObservation {
        WindowObservation {
            values: WindowValues {
                account_id: account.account_id.clone(),
                agent: account.agent.clone(),
                limit_provider: account.limit_provider,
                window_kind: self.window_kind,
                scope: self.scope,
                label: self.label,
                used_percent: Some(self.used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: status_from_used_percent(Some(self.used_percent)),
                reset_at_ms: self.reset_at_ms,
                window_seconds: self.window_seconds,
                observed_at_ms,
                source: LimitSource::AgentOutput,
                source_detail: Some(route.source_detail().to_string()),
                device_id: device_id.to_string(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: self.reset_basis,
        }
    }
}

/// What a screen showed, once recognised.
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenState {
    /// The usage screen, read in full (at least one window).
    Reading {
        /// Its windows.
        windows: Vec<ScreenWindow>,
        /// The plan the agent reported, when it states one (Codex's
        /// `planType`); a fixed spelling, never an account name.
        plan: Option<String>,
    },
    /// A login, OAuth or device-code screen, or the agent's "not logged in"
    /// answer. The driver presses nothing more.
    SignedOut,
    /// The agent answered that this credential has no plan usage to show
    /// (Claude Code's cost-only `/usage` of a credential that is not a
    /// subscription login; Codex's "chatgpt authentication required" for an
    /// API key).
    NoPlanUsage,
    /// The usage screen itself, but without any usage: the agent's usage
    /// call failed or was not answered ("data not available yet").
    NoReading,
}

/// A recognised screen: which variant matched, and what it showed.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenRead {
    /// The route read.
    pub route: ScreenRoute,
    /// The variant id that matched.
    pub variant: &'static str,
    /// What the screen showed.
    pub state: ScreenState,
}

/// Read `input` through `route`'s variants. Exactly one variant must match
/// and parse in full; otherwise the error names the class (and the variant
/// when one was recognised), and nothing of the screen is kept.
pub fn read_screen(route: ScreenRoute, input: &ScreenInput) -> Result<ScreenRead, VariantError> {
    let (variant, state) = read_variant(route.variants(), input)?;
    Ok(ScreenRead {
        route,
        variant,
        state,
    })
}

/// The pattern id a drift of the screen variant `variant` names (spec
/// § Field paths, rule 4: an `agent_output` report names the parser's own
/// pattern id as its single path segment, never any part of the screen;
/// milestone AL22): the anchor whose parse failed. The variants whose parse
/// cannot fail (a sign-in or a no-usage screen) name the screen as a whole.
pub fn anchor_of_variant(variant: &str) -> &'static str {
    match variant {
        "p_usage_v1" => "claude_print_usage_line",
        "tui_usage_wide_v1" => "claude_usage_window_block",
        "app_server_v2" => "codex_rate_limits_answer",
        "tui_status_v1" => "codex_status_limits_row",
        "tui_model_usage_v1" => "gemini_model_usage_row",
        _ => "usage_screen",
    }
}

/// The drift of a screen read as a breakage report describes it (milestone
/// AL22): `unknown_variant`, or the field class with the recognised
/// variant's pattern id ([`anchor_of_variant`]) as its one path.
pub fn drift_detail(error: &VariantError) -> crate::breakage::DriftDetail {
    let anchor = match error {
        VariantError::Parse { variant, .. } => anchor_of_variant(variant),
        VariantError::UnknownVariant { .. } => "usage_screen",
    };
    crate::breakage::DriftDetail::of_anchored(
        error,
        crate::breakage::ClassMapping::Document,
        ah_breakage_report::FieldPath::root().push_key(anchor),
    )
}

/// Every variant id of `surface`, across its routes, in route order (the
/// ids registered for the surface in the breakage registry).
pub fn surface_variant_ids(surface: ScreenSurface) -> Vec<&'static str> {
    surface
        .routes()
        .iter()
        .flat_map(|route| route.variants().iter().map(|variant| variant.id))
        .collect()
}

/// A used share as the screens state it: finite and within
/// `0..=SCREEN_USED_PERCENT_MAX`.
pub(crate) fn checked_used_percent(value: f64) -> Result<f64, crate::variants::FieldClass> {
    if value.is_finite() && (0.0..=SCREEN_USED_PERCENT_MAX).contains(&value) {
        Ok(value)
    } else {
        Err(crate::variants::FieldClass::OutOfRange)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variants::is_variant_id;

    #[test]
    fn every_variant_id_is_registrable_and_unique_per_surface() {
        for surface in ScreenSurface::ALL {
            let ids = surface_variant_ids(*surface);
            assert!(!ids.is_empty());
            let mut unique = ids.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), ids.len(), "{ids:?}");
            for id in ids {
                assert!(is_variant_id(id), "{id}");
            }
        }
    }

    #[test]
    fn routes_name_their_surface_and_agent() {
        for route in ScreenRoute::ALL {
            assert!(route.surface().routes().contains(route));
        }
        assert_eq!(
            ScreenSurface::for_agent(AgentSoftware::Codex),
            Some(ScreenSurface::CodexStatus)
        );
        assert_eq!(ScreenSurface::for_agent(AgentSoftware::Grok), None);
    }
}
