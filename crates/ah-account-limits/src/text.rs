// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore AKST AKDT

//! The agents' limit messages: the passive `agent_output` source
//! (`specs/Account-Limits-Dashboard.md` § Collectors, "Rank 3: agent
//! output"; milestone AL19b of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! When a subscription agent is refused for a usage limit it prints a message
//! that names the reset. [`parse_agent_limit_message`] reads one such message
//! and returns a `limited` window with that reset, and nothing more: no used
//! share, no account name, no part of the message. The daemon's session
//! output subscriber (`ah-rest-server`'s
//! `account_limits::agent_output::AgentLimitMessageObserver`) hands it the
//! agent-level output of every session and records what it returns for the
//! account the session's ledger names at the time.
//!
//! **Patterns.** Each agent has a [`MessageSurface`] with the fixed line
//! prefixes its limit messages start with (the **anchors**) and its declared
//! patterns ([`crate::variants::Variant`]s, registered for the surface in
//! `ah_breakage_report::registry`). Each pattern is cited to the client
//! source or bundle it was read from, and states the agent versions that
//! print it:
//!
//! * **Claude Code** (2.1.300 bundle; Claude Code is not among the
//!   `third-party/` clones): a refused request renders
//!   `` `You've hit your ${name}${resets}${suffix}` `` (the bundle's `at`),
//!   where the name comes from the rate-limit type (`five_hour` → `session
//!   limit`, `seven_day` → `weekly limit`, `seven_day_opus` → `Opus limit`,
//!   `seven_day_sonnet` → `Sonnet limit`, the overage and spend states their
//!   own names) and `resets` is `` ` · resets ${dA(resetsAt, true)}` ``:
//!   `3pm (America/New_York)` on the same day, `Oct 27, 3pm (UTC)` on
//!   another, with the year after the day in another year. Pattern
//!   `hit_your_limit_v1`.
//! * **Codex** (`third-party/codex/codex-rs/protocol/src/error.rs`,
//!   `UsageLimitReachedError`'s `Display`, `retry_suffix`,
//!   `format_retry_timestamp`): "You’ve hit your usage limit. … Try again at
//!   3:05 PM." (or "… or try again at …"), in the agent's local time, with
//!   `%b %-d<suffix>, %Y %-I:%M %p` ("Mar 4th, 2026 3:05 PM") when the reset
//!   falls on another local day; "Try again later." without a reset. Pattern
//!   `usage_limit_at_v2`, from 0.53.0 (rust-v0.53.0 first carries commit
//!   dcf73970d2, "rate limit errors now provide absolute time"). Before it,
//!   from rust-v0.24.0, the suffix was relative: "Try again in 3 hours 32
//!   minutes." (`format_reset_duration`: days, hours, minutes, or "less than
//!   a minute"). Pattern `usage_limit_in_v1`. A limit of one model
//!   ("You’ve hit your usage limit for <model>. Switch to another model now,
//!   …") names the model by free text and is not the account's window:
//!   pattern `model_usage_limit_v1`, which records nothing.
//! * **Gemini CLI** (`third-party/gemini-cli` at 76e4d7c04,
//!   `packages/cli/src/ui/hooks/useQuotaAndFallback.ts`): a terminal quota
//!   error renders the lines "Usage limit reached for <model>." (`all Pro
//!   models` for a Pro model), "Access resets at <time>." (`Intl` `en-US`
//!   `h:mm AM` with a short zone name: `UTC`, `GMT+2`, `PDT`), then the
//!   `/stats` and `/model` hints. Pattern `usage_limit_reached_v1`. The
//!   capacity form ("We are currently experiencing high demand …") is the
//!   service's, not the account's limit, and has no anchor here.
//!
//! **What is a match.** A message holds a limit message only when one of its
//! lines *starts* with an anchor of the session's agent, after the frame and
//! status markers a terminal draws (`│`, `■`, `●`, `⎿`, …) and an `ERROR: `
//! prefix. Anything else is ordinary output and yields `None`: code, prose
//! and quotations that mention a limit (a quoted or bulleted copy of the
//! message included) do not start with the anchor.
//!
//! **Outcomes.** An anchored line is read through the agent's patterns for
//! its version ([`crate::variants::read_variant`], exactly one must match):
//!
//! * [`AgentLimitMessage::Limited`]: the window and its reset;
//! * [`AgentLimitMessage::NoReading`]: a known limit message that states no
//!   window Agent Harbor records: no reset ("Try again later."), a reset in
//!   a time zone the clock cannot place, a spend, credit or per-model limit;
//! * [`AgentLimitMessage::Drift`]: the anchor of a limit message, but no
//!   pattern for the version, or a pattern whose reset or window did not
//!   parse. It is reported only through the opt-in breakage path (milestone
//!   AL22) and holds identifiers only.
//!
//! **Privacy.** Nothing of the message is kept: the window's scope and
//! label are fixed spellings chosen by the pattern, never copied text, and
//! an outcome's `Debug` holds identifiers only.
//!
//! **Time.** A reset is read at the [`MessageClock`] the caller captured the
//! message with: its `now_ms` (the event's time) fixes a time without a date
//! to its next occurrence, and its offset places a local time. A zone the
//! message names is placed when it is a tz database zone (any IANA name,
//! through `chrono-tz`, at the offset it has on the reset's day, so a reset
//! after a daylight-saving change is not an hour off), a UTC spelling, the
//! clock's own zone, an explicit `GMT±h[:mm]`, or one of the fixed North
//! American abbreviations `Intl` prints for `en-US`; any other yields
//! `NoReading`. A local time without a zone (Codex) is placed in the clock's
//! zone the same way when its name is a tz database one. A
//! reset must lie between the line (less a minute) and the longest window the
//! message names plus an hour (`bounded_reset`); one outside is drift
//! (`out_of_range`), so a line the agent forges cannot hold an account limited
//! longer than a real window could.

use ah_domain_types::AgentSoftware;
use ah_domain_types::model_defaults::identifiers;
use chrono::{LocalResult, Offset as _, TimeZone as _};
use chrono_tz::Tz;

use crate::breakage::{Breakage, ClassMapping, DriftDetail};
use crate::model::{
    FIVE_HOURS_SECONDS, LimitProvider, LimitSource, ObservationId, ResetBasis, SEVEN_DAYS_SECONDS,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use crate::screens::ScreenClock;
use crate::screens::text::{
    is_utc_zone_name, local_time_ms, month_number, next_clock_time, parse_clock, parse_clock_12h,
    trim_frame,
};
use crate::variants::{FieldClass, Variant, VariantError, read_variant};

/// The clock and time zone a message was captured with: the same shape as a
/// screen's ([`ScreenClock`]). `now_ms` is when the agent printed the message
/// (the session event's time); `utc_offset_minutes` and `zone_name` are the
/// agent process's local zone, which it inherits from the daemon that
/// launched it.
pub type MessageClock = ScreenClock;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// How many lines after the anchored one a pattern may read (Gemini CLI's
/// reset is on the next line).
const FOLLOWING_LINES: usize = 4;

/// One agent's limit messages (the breakage registry's surface).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MessageSurface {
    /// Claude Code's "You've hit your … limit" messages.
    ClaudeCode,
    /// Codex's "You’ve hit your usage limit" messages.
    Codex,
    /// Gemini CLI's "Usage limit reached for …" messages.
    GeminiCli,
}

impl MessageSurface {
    /// Every surface.
    pub const ALL: &'static [MessageSurface] = &[
        MessageSurface::ClaudeCode,
        MessageSurface::Codex,
        MessageSurface::GeminiCli,
    ];

    /// The surface id (`ah_breakage_report::registry`).
    pub fn id(self) -> &'static str {
        match self {
            MessageSurface::ClaudeCode => "anthropic.claude_code_limit_message",
            MessageSurface::Codex => "openai_chatgpt.codex_limit_message",
            MessageSurface::GeminiCli => "google_code_assist.gemini_cli_limit_message",
        }
    }

    /// The agent that prints it.
    pub fn agent(self) -> AgentSoftware {
        match self {
            MessageSurface::ClaudeCode => AgentSoftware::Claude,
            MessageSurface::Codex => AgentSoftware::Codex,
            MessageSurface::GeminiCli => AgentSoftware::Gemini,
        }
    }

    /// Whose limit the message reports: the agent's subscription login,
    /// the only credential these messages are printed for.
    pub fn limit_provider(self) -> LimitProvider {
        match self {
            MessageSurface::ClaudeCode => LimitProvider::Anthropic,
            MessageSurface::Codex => LimitProvider::OpenAiChatgpt,
            MessageSurface::GeminiCli => LimitProvider::GoogleCodeAssist,
        }
    }

    /// The surface of `agent`, if it prints limit messages this module
    /// knows.
    pub fn for_agent(agent: AgentSoftware) -> Option<MessageSurface> {
        MessageSurface::ALL.iter().copied().find(|surface| surface.agent() == agent)
    }

    /// The observations' `source_detail`: a fixed spelling naming the
    /// surface, never message text.
    pub fn source_detail(self) -> &'static str {
        match self {
            MessageSurface::ClaudeCode => "claude-code limit message",
            MessageSurface::Codex => "codex limit message",
            MessageSurface::GeminiCli => "gemini-cli limit message",
        }
    }

    /// The fixed line prefixes a limit message starts with.
    fn anchors(self) -> &'static [&'static str] {
        match self {
            MessageSurface::ClaudeCode => CLAUDE_ANCHORS,
            MessageSurface::Codex => CODEX_ANCHORS,
            MessageSurface::GeminiCli => GEMINI_ANCHORS,
        }
    }

    /// The declared patterns, every version.
    fn patterns(self) -> &'static [MessagePattern] {
        match self {
            MessageSurface::ClaudeCode => CLAUDE_PATTERNS,
            MessageSurface::Codex => CODEX_PATTERNS,
            MessageSurface::GeminiCli => GEMINI_PATTERNS,
        }
    }

    /// Every pattern id of the surface (the variant ids registered for it).
    pub fn variant_ids(self) -> Vec<&'static str> {
        self.patterns().iter().map(|pattern| pattern.variant.id).collect()
    }
}

/// The agent versions a pattern is printed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Versions {
    /// Every version this module knows of.
    Any,
    /// From this version on.
    From(Version),
    /// Before this version.
    Before(Version),
}

/// A `major.minor.patch` agent version.
type Version = (u64, u64, u64);

impl Versions {
    /// Whether a pattern of these versions applies to `version`. An unknown
    /// version (`None`: a placeholder such as `latest`) admits every
    /// pattern; their recognising rules are disjoint, so exactly-one still holds.
    fn admits(self, version: Option<Version>) -> bool {
        match (self, version) {
            (Versions::Any, _) | (_, None) => true,
            (Versions::From(from), Some(version)) => version >= from,
            (Versions::Before(before), Some(version)) => version < before,
        }
    }
}

/// The first `N.N[.N]` in a version spelling (`0.52.0`, `codex-cli 0.52.0`,
/// `2.1.300 (Claude Code)`), or `None`.
fn parse_version(text: &str) -> Option<Version> {
    let start = text.find(|ch: char| ch.is_ascii_digit())?;
    let token: &str = text[start..]
        .split(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .next()
        .unwrap_or("");
    let mut parts = token.split('.').map(|part| part.parse::<u64>().ok());
    let major = parts.next()??;
    let minor = parts.next()??;
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

/// One declared pattern: a variant, the versions that print it, and the
/// pattern id a drift of it names as its one field-path segment.
struct MessagePattern {
    variant: Variant<MessageInput, PatternReading>,
    versions: Versions,
    anchor_id: &'static str,
}

/// What a pattern reads: the anchored line (markers stripped) and the lines
/// after it, with the capture clock.
#[derive(Debug, Clone)]
struct MessageInput {
    line: String,
    following: Vec<String>,
    clock: MessageClock,
}

/// A pattern's reading.
#[derive(Debug, Clone, PartialEq)]
enum PatternReading {
    Window(MessageWindow),
    NoReading,
}

/// The window a limit message reports.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageWindow {
    /// The window's period.
    pub window_kind: WindowKind,
    /// `""` for the account-wide window; otherwise the pattern's fixed scope
    /// spelling (`opus`, `pro`).
    pub scope: String,
    /// The pattern's fixed label for the window.
    pub label: Option<String>,
    /// When it resets, Unix milliseconds.
    pub reset_at_ms: i64,
    /// Whether the message gave a time (absolute) or a "try again in"
    /// duration.
    pub reset_basis: ResetBasis,
    /// The window's length in seconds, when the message names a window of a
    /// known length.
    pub window_seconds: Option<i64>,
}

impl MessageWindow {
    /// The observation of this window for `account_id` (`<agent>:<name>`)
    /// of `agent` (`AgentSoftware::cli_arg`), read by `device_id` at
    /// `observed_at_ms` from `surface`: `source = agent_output`, status
    /// `limited`, the reset and nothing more.
    pub fn into_observation(
        self,
        account_id: &str,
        agent: &str,
        device_id: &str,
        observed_at_ms: i64,
        surface: MessageSurface,
    ) -> WindowObservation {
        WindowObservation {
            values: WindowValues {
                account_id: account_id.to_string(),
                agent: agent.to_string(),
                limit_provider: surface.limit_provider(),
                window_kind: self.window_kind,
                scope: self.scope,
                label: self.label,
                used_percent: None,
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Limited,
                reset_at_ms: Some(self.reset_at_ms),
                window_seconds: self.window_seconds,
                observed_at_ms,
                source: LimitSource::AgentOutput,
                source_detail: Some(surface.source_detail().to_string()),
                device_id: device_id.to_string(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: self.reset_basis,
        }
    }
}

/// What a message that holds an agent's limit anchor reads as (module docs,
/// "Outcomes"). Holds identifiers and the parsed window only.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentLimitMessage {
    /// A limit message read in full.
    Limited {
        /// The agent's surface.
        surface: MessageSurface,
        /// The pattern that matched.
        variant: &'static str,
        /// The limited window.
        window: MessageWindow,
    },
    /// A known limit message that states no window Agent Harbor records.
    NoReading {
        /// The agent's surface.
        surface: MessageSurface,
        /// The pattern that matched.
        variant: &'static str,
    },
    /// The anchor of a limit message, unreadable: no pattern for the
    /// version, or a pattern whose fields did not parse.
    Drift {
        /// The agent's surface.
        surface: MessageSurface,
        /// What failed (identifiers only).
        error: VariantError,
    },
}

impl AgentLimitMessage {
    /// The surface the message was read on.
    pub fn surface(&self) -> MessageSurface {
        match self {
            AgentLimitMessage::Limited { surface, .. }
            | AgentLimitMessage::NoReading { surface, .. }
            | AgentLimitMessage::Drift { surface, .. } => *surface,
        }
    }

    /// The reportable occurrence of a drift (milestone AL22), `None`
    /// otherwise: `unknown_variant`, or the field class with the pattern's
    /// id as the one path segment (spec § Field paths, rule 4).
    pub fn breakage(&self) -> Option<Breakage> {
        let AgentLimitMessage::Drift { surface, error } = self else {
            return None;
        };
        let detail = match error {
            VariantError::UnknownVariant { .. } => DriftDetail::unknown_variant(),
            VariantError::Parse { variant, .. } => DriftDetail::of_anchored(
                error,
                ClassMapping::Document,
                ah_breakage_report::FieldPath::root()
                    .push_key(anchor_of_pattern(*surface, variant)),
            ),
        };
        Some(Breakage::Drift {
            surface: surface.id(),
            detail,
        })
    }
}

/// The drift path segment of `variant` of `surface`.
fn anchor_of_pattern(surface: MessageSurface, variant: &str) -> &'static str {
    surface
        .patterns()
        .iter()
        .find(|pattern| pattern.variant.id == variant)
        .map(|pattern| pattern.anchor_id)
        .unwrap_or("limit_message")
}

/// Whether `text` might hold any agent's limit message: a cheap test a
/// caller runs before it copies the text anywhere. A `true` is confirmed by
/// [`parse_agent_limit_message`].
pub fn may_hold_limit_message(text: &str) -> bool {
    MessageSurface::ALL
        .iter()
        .flat_map(|surface| surface.anchors().iter())
        .any(|anchor| text.contains(anchor))
}

/// Read `line` (one output line, or a message of several lines) that
/// `agent` at `version` printed at `now` (module docs). `None` when it holds
/// no line that starts with one of the agent's anchors, which is ordinary
/// output; otherwise the reading, a known message without one, or a drift.
pub fn parse_agent_limit_message(
    agent: AgentSoftware,
    version: Option<&str>,
    line: &str,
    now: &MessageClock,
) -> Option<AgentLimitMessage> {
    let surface = MessageSurface::for_agent(agent)?;
    let lines: Vec<&str> = line.lines().map(strip_markers).collect();
    let index = lines
        .iter()
        .position(|line| surface.anchors().iter().any(|anchor| line.starts_with(anchor)))?;
    let input = MessageInput {
        line: lines[index].to_string(),
        following: lines[index + 1..]
            .iter()
            .take(FOLLOWING_LINES)
            .map(|line| line.to_string())
            .collect(),
        clock: now.clone(),
    };
    let version = version.and_then(parse_version);
    let variants: Vec<Variant<MessageInput, PatternReading>> = surface
        .patterns()
        .iter()
        .filter(|pattern| pattern.versions.admits(version))
        .map(|pattern| Variant {
            id: pattern.variant.id,
            recognise: pattern.variant.recognise,
            parse: pattern.variant.parse,
        })
        .collect();
    Some(match read_variant(&variants, &input) {
        Ok((variant, PatternReading::Window(window))) => AgentLimitMessage::Limited {
            surface,
            variant,
            window,
        },
        Ok((variant, PatternReading::NoReading)) => {
            AgentLimitMessage::NoReading { surface, variant }
        }
        Err(error) => AgentLimitMessage::Drift { surface, error },
    })
}

/// A line without the terminal frame and status markers in front of it, and
/// without an `ERROR: ` prefix. Markdown's quote and list markers (`>`, `-`,
/// `*`) are kept, so a quoted or listed copy of a message is not a match.
fn strip_markers(line: &str) -> &str {
    const MARKERS: &[char] = &['■', '●', '⏺', '⎿', '✕', '✗', '✘', '⚠', '\u{fe0f}', '⨯'];
    let line = trim_frame(line).trim_start_matches(MARKERS).trim_start();
    ["ERROR: ", "Error: ", "error: "]
        .iter()
        .find_map(|prefix| line.strip_prefix(prefix))
        .unwrap_or(line)
        .trim_start()
}

/// The UTC offset, in minutes, of a zone a message names: a UTC spelling,
/// the clock's own zone, an explicit `GMT±h[:mm]` / `UTC±h[:mm]`, or a North
/// American abbreviation `Intl` `en-US` prints (a fixed table: each names one
/// offset). `None` for any other zone: a time in it would be a guess.
fn zone_offset(zone: &str, clock: &MessageClock) -> Option<i32> {
    if is_utc_zone_name(zone) {
        return Some(0);
    }
    if clock.zone_name.as_deref() == Some(zone) {
        return Some(clock.utc_offset_minutes);
    }
    if let Some(offset) = zone.strip_prefix("GMT").or_else(|| zone.strip_prefix("UTC")) {
        let (sign, rest) = match offset.as_bytes().first() {
            Some(b'+') => (1, &offset[1..]),
            Some(b'-') => (-1, &offset[1..]),
            _ => return None,
        };
        let (hours, minutes) = rest.split_once(':').unwrap_or((rest, "0"));
        let hours: i32 = small_number(hours)?;
        let minutes: i32 = small_number(minutes)?;
        if hours > 14 || minutes > 59 {
            return None;
        }
        return Some(sign * (hours * 60 + minutes));
    }
    const NORTH_AMERICA: &[(&str, i32)] = &[
        ("EST", -300),
        ("EDT", -240),
        ("CST", -360),
        ("CDT", -300),
        ("MST", -420),
        ("MDT", -360),
        ("PST", -480),
        ("PDT", -420),
        ("AKST", -540),
        ("AKDT", -480),
        ("HST", -600),
    ];
    NORTH_AMERICA.iter().find(|(name, _)| *name == zone).map(|(_, offset)| *offset)
}

fn small_number(text: &str) -> Option<i32> {
    (!text.is_empty() && text.len() <= 2 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The tz database zone `name` is, if it is one (`America/New_York`, `UTC`;
/// <https://www.iana.org/time-zones>, through `chrono-tz`).
fn zone_of(name: &str) -> Option<Tz> {
    name.parse().ok()
}

/// How a zone a message names is placed: its offset at the clock's time,
/// and its tz database zone when it is one, so that a reset after a
/// daylight-saving change is placed at that day's offset ([`placed`]).
/// `None` for a zone neither the tz database nor [`zone_offset`] knows.
fn placed_zone(zone: &str, clock: &MessageClock) -> Option<(i32, Option<Tz>)> {
    if let Some(tz) = zone_of(zone) {
        return Some((offset_at(tz, clock.now_ms)?, Some(tz)));
    }
    Some((zone_offset(zone, clock)?, None))
}

/// The clock's own zone (a local time the message prints without naming
/// one): its offset, and its tz database zone when its name is one.
fn clock_zone(clock: &MessageClock) -> (i32, Option<Tz>) {
    let tz = clock.zone_name.as_deref().and_then(zone_of);
    (clock.utc_offset_minutes, tz)
}

/// `tz`'s UTC offset in minutes at `at_ms`.
fn offset_at(tz: Tz, at_ms: i64) -> Option<i32> {
    let time = chrono::DateTime::from_timestamp_millis(at_ms)?;
    Some(tz.offset_from_utc_datetime(&time.naive_utc()).fix().local_minus_utc() / 60)
}

/// `at_ms`, computed as a local civil time at `offset_minutes` (the offset
/// at the line's time), placed in `tz` when the zone is a tz database one:
/// the same wall-clock time at the offset `tz` has on the reset's day. A
/// wall-clock time a fall-back change repeats is its later instant, and one
/// a spring-forward change skips is placed an hour on: either way the later
/// reset, so that an account is never shown available early.
fn placed(at_ms: i64, offset_minutes: i32, tz: Option<Tz>) -> Result<i64, FieldClass> {
    let Some(tz) = tz else {
        return Ok(at_ms);
    };
    let local = at_ms
        .checked_add(i64::from(offset_minutes) * MINUTE_MS)
        .and_then(chrono::DateTime::from_timestamp_millis)
        .ok_or(FieldClass::OutOfRange)?
        .naive_utc();
    let instant = match tz.from_local_datetime(&local) {
        LocalResult::Single(time) => Some(time),
        LocalResult::Ambiguous(earlier, later) => Some(earlier.max(later)),
        LocalResult::None => tz.from_local_datetime(&(local + chrono::Duration::hours(1))).latest(),
    };
    instant.map(|time| time.timestamp_millis()).ok_or(FieldClass::TypeMismatch)
}

/// How far past the longest window a printed reset may lie: Claude Code
/// prints a reset to the hour (`3pm`), so a reset an hour past a window
/// opened just now is still that window's.
const RESET_SLACK_MS: i64 = HOUR_MS;

/// `reset_at_ms` when it lies where a limit printed at `now_ms` can reset:
/// not before the line (less a minute), and no later than the longest window
/// the message can name (`max_seconds`) plus [`RESET_SLACK_MS`]. Anything
/// else is [`FieldClass::OutOfRange`], a drift that records nothing. The
/// bound keeps a line the agent forges (its own prose starting with the
/// anchor, or a tool's output it repeats) from holding an account limited
/// for longer than a real window could, and from recording a reset already
/// past.
fn bounded_reset(reset_at_ms: i64, now_ms: i64, max_seconds: i64) -> Result<i64, FieldClass> {
    let latest = now_ms
        .saturating_add(max_seconds.saturating_mul(1_000))
        .saturating_add(RESET_SLACK_MS);
    if reset_at_ms < now_ms.saturating_sub(MINUTE_MS) || reset_at_ms > latest {
        return Err(FieldClass::OutOfRange);
    }
    Ok(reset_at_ms)
}

/// `clock` read in another offset (a zone the message named).
fn clock_in(clock: &MessageClock, offset_minutes: i32, zone: &str) -> MessageClock {
    MessageClock {
        now_ms: clock.now_ms,
        utc_offset_minutes: offset_minutes,
        zone_name: Some(zone.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Claude Code

const CLAUDE_ANCHORS: &[&str] = &["You've hit your ", "You\u{2019}ve hit your "];

const CLAUDE_PATTERNS: &[MessagePattern] = &[MessagePattern {
    variant: Variant {
        id: "hit_your_limit_v1",
        recognise: claude_hit_your_limit,
        parse: parse_claude_hit_your_limit,
    },
    versions: Versions::Any,
    anchor_id: "claude_limit_line",
}];

/// The limit names of the plan windows: kind, scope, label, length.
const CLAUDE_WINDOWS: &[(&str, WindowKind, &str, &str, i64)] = &[
    (
        "session limit",
        WindowKind::Rolling5h,
        "",
        "five_hour",
        FIVE_HOURS_SECONDS,
    ),
    (
        "weekly limit",
        WindowKind::Weekly,
        "",
        "seven_day",
        SEVEN_DAYS_SECONDS,
    ),
    (
        "Opus limit",
        WindowKind::Weekly,
        identifiers::OPUS,
        "seven_day_opus",
        SEVEN_DAYS_SECONDS,
    ),
    (
        "Sonnet limit",
        WindowKind::Weekly,
        identifiers::SONNET,
        "seven_day_sonnet",
        SEVEN_DAYS_SECONDS,
    ),
];

/// The limit names of the bundle's other refusals: the overage, credit and
/// spend states and fast mode. None of them is a plan window.
const CLAUDE_OTHER_LIMITS: &[&str] = &[
    "Fable limit",
    "usage limit",
    "limit",
    "usage credit limit",
    "fast limit",
    "team's shared budget",
    "monthly spend limit",
    "monthly limit",
    "individual spend limit",
    "individual usage limit",
    "org's monthly spend limit",
    "channel's monthly spend limit",
    "channel's monthly usage limit",
];

fn claude_limit_name(line: &str) -> &str {
    let rest = CLAUDE_ANCHORS.iter().find_map(|anchor| line.strip_prefix(anchor)).unwrap_or("");
    rest.split(" \u{b7} ").next().unwrap_or("").trim().trim_end_matches('.')
}

fn claude_hit_your_limit(input: &MessageInput) -> bool {
    CLAUDE_ANCHORS.iter().any(|anchor| input.line.starts_with(anchor))
}

fn parse_claude_hit_your_limit(input: &MessageInput) -> Result<PatternReading, FieldClass> {
    let name = claude_limit_name(&input.line);
    let Some(&(_, window_kind, scope, label, window_seconds)) =
        CLAUDE_WINDOWS.iter().find(|(known, ..)| *known == name)
    else {
        return if CLAUDE_OTHER_LIMITS.contains(&name) {
            Ok(PatternReading::NoReading)
        } else {
            // A limit this pattern does not know: a new window or state.
            Err(FieldClass::TypeMismatch)
        };
    };
    // `· resets <time>` is present only when the server sent a reset.
    let Some(reset) = input.line.split(" \u{b7} ").find_map(|part| part.strip_prefix("resets "))
    else {
        return Ok(PatternReading::NoReading);
    };
    let zone = reset
        .trim()
        .rsplit_once(" (")
        .and_then(|(_, zone)| zone.strip_suffix(')'))
        .ok_or(FieldClass::MissingField)?;
    let Some((offset, tz)) = placed_zone(zone, &input.clock) else {
        return Ok(PatternReading::NoReading);
    };
    let reset_at_ms =
        crate::screens::claude::parse_reset(reset, &clock_in(&input.clock, offset, zone))?;
    let reset_at_ms = placed(reset_at_ms, offset, tz)?;
    let reset_at_ms = bounded_reset(reset_at_ms, input.clock.now_ms, window_seconds)?;
    Ok(PatternReading::Window(MessageWindow {
        window_kind,
        scope: scope.to_string(),
        label: Some(label.to_string()),
        reset_at_ms,
        reset_basis: ResetBasis::Absolute,
        window_seconds: Some(window_seconds),
    }))
}

// ---------------------------------------------------------------------------
// Codex

const CODEX_ANCHORS: &[&str] = &[
    "You\u{2019}ve hit your usage limit",
    "You've hit your usage limit",
];

/// The first Codex release that prints an absolute retry time.
const CODEX_ABSOLUTE_RETRY_SINCE: Version = (0, 53, 0);

const CODEX_PATTERNS: &[MessagePattern] = &[
    MessagePattern {
        variant: Variant {
            id: "usage_limit_at_v2",
            recognise: codex_retry_at,
            parse: parse_codex_retry_at,
        },
        versions: Versions::From(CODEX_ABSOLUTE_RETRY_SINCE),
        anchor_id: "codex_retry_at",
    },
    MessagePattern {
        variant: Variant {
            id: "usage_limit_in_v1",
            recognise: codex_retry_in,
            parse: parse_codex_retry_in,
        },
        versions: Versions::Before(CODEX_ABSOLUTE_RETRY_SINCE),
        anchor_id: "codex_retry_in",
    },
    MessagePattern {
        variant: Variant {
            id: "model_usage_limit_v1",
            recognise: codex_model_limit,
            parse: no_reading,
        },
        versions: Versions::Any,
        anchor_id: "codex_limit_line",
    },
];

const CODEX_MODEL_LIMIT: &[&str] = &[
    "You\u{2019}ve hit your usage limit for ",
    "You've hit your usage limit for ",
];

fn codex_model_limit(input: &MessageInput) -> bool {
    CODEX_MODEL_LIMIT.iter().any(|anchor| input.line.starts_with(anchor))
}

fn codex_retry_at(input: &MessageInput) -> bool {
    !codex_model_limit(input)
        && (input.line.contains("ry again at ") || input.line.contains("ry again later"))
}

fn codex_retry_in(input: &MessageInput) -> bool {
    !codex_model_limit(input) && input.line.contains("ry again in ")
}

fn no_reading(_: &MessageInput) -> Result<PatternReading, FieldClass> {
    Ok(PatternReading::NoReading)
}

/// The text after the last `marker` up to the sentence's closing period.
fn after_last<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let (_, rest) = line.rsplit_once(marker)?;
    Some(rest.trim().trim_end_matches('.').trim())
}

/// The longest window a Codex usage limit can be (the plan's weekly one):
/// the message names no window, so its reset is bounded by the longest.
const CODEX_LONGEST_WINDOW_SECONDS: i64 = SEVEN_DAYS_SECONDS;

/// A Codex usage-limit window: the message names no window, so its kind is
/// `other` (account-wide), labelled by the pattern; its reset bounded
/// ([`bounded_reset`]).
fn codex_window(
    reset_at_ms: i64,
    reset_basis: ResetBasis,
    now_ms: i64,
) -> Result<PatternReading, FieldClass> {
    let reset_at_ms = bounded_reset(reset_at_ms, now_ms, CODEX_LONGEST_WINDOW_SECONDS)?;
    Ok(PatternReading::Window(MessageWindow {
        window_kind: WindowKind::Other,
        scope: String::new(),
        label: Some("usage_limit".to_string()),
        reset_at_ms,
        reset_basis,
        window_seconds: None,
    }))
}

fn parse_codex_retry_at(input: &MessageInput) -> Result<PatternReading, FieldClass> {
    let Some(when) = after_last(&input.line, "ry again at ") else {
        // "Try again later.": no reset.
        return Ok(PatternReading::NoReading);
    };
    // Codex prints the reset in its own local zone, naming none.
    let (offset, tz) = clock_zone(&input.clock);
    let now_ms = input.clock.now_ms;
    let reset_at_ms = match parse_clock(when) {
        // `%-I:%M %p`: the reset falls on the local day of the message.
        Some(clock) => next_clock_time(clock, now_ms, offset),
        // `%b %-d<suffix>, %Y %-I:%M %p`.
        None => parse_codex_date_time(when, offset),
    };
    codex_window(
        placed(reset_at_ms.ok_or(FieldClass::TypeMismatch)?, offset, tz)?,
        ResetBasis::Absolute,
        now_ms,
    )
}

/// `Mar 4th, 2026 3:05 PM` in local time at `offset`.
fn parse_codex_date_time(text: &str, offset: i32) -> Option<i64> {
    let (month_day, rest) = text.split_once(", ")?;
    let (month, day_text) = month_day.split_once(' ')?;
    let month = month_number(month)?;
    let digits = day_text.trim_end_matches(|ch: char| ch.is_ascii_alphabetic());
    let day: i64 = digits.parse().ok().filter(|day| (1..=31).contains(day))?;
    // The suffix must be the one `day_suffix` prints for the day.
    if format!("{day}{}", day_text_suffix(day)) != day_text {
        return None;
    }
    let (year, clock) = rest.split_once(' ')?;
    if year.len() != 4 {
        return None;
    }
    let year: i64 = year.parse().ok()?;
    let clock = parse_clock_12h(clock)?;
    local_time_ms((year, month, day), clock, offset)
}

/// Codex's `day_suffix`.
fn day_text_suffix(day: i64) -> &'static str {
    match day {
        11..=13 => "th",
        _ => match day % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    }
}

fn parse_codex_retry_in(input: &MessageInput) -> Result<PatternReading, FieldClass> {
    let duration = after_last(&input.line, "ry again in ").ok_or(FieldClass::MissingField)?;
    if duration == "less than a minute" {
        // Over within the minute: nothing worth recording.
        return Ok(PatternReading::NoReading);
    }
    let duration_ms = parse_codex_duration(duration).ok_or(FieldClass::TypeMismatch)?;
    codex_window(
        input.clock.now_ms.saturating_add(duration_ms),
        ResetBasis::Relative,
        input.clock.now_ms,
    )
}

/// `format_reset_duration`: up to three `N day(s)`, `N hour(s)`,
/// `N minute(s)` parts, largest first.
fn parse_codex_duration(text: &str) -> Option<i64> {
    let words: Vec<&str> = text.split(' ').collect();
    if words.is_empty() || !words.len().is_multiple_of(2) || words.len() > 6 {
        return None;
    }
    let mut total = 0i64;
    let mut last_rank = 0;
    for pair in words.chunks(2) {
        // Days are unbounded in the source; four digits is ample.
        let digits = pair[0];
        if digits.is_empty()
            || digits.len() > 4
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let count: i64 = digits.parse().ok()?;
        let (rank, unit_ms, singular) = match pair[1] {
            "day" | "days" => (1, DAY_MS, "day"),
            "hour" | "hours" => (2, HOUR_MS, "hour"),
            "minute" | "minutes" => (3, MINUTE_MS, "minute"),
            _ => return None,
        };
        // Largest unit first, each once, plural exactly when not one.
        if rank <= last_rank || count == 0 || (count == 1) != (pair[1] == singular) {
            return None;
        }
        last_rank = rank;
        total = total.checked_add(count.checked_mul(unit_ms)?)?;
    }
    Some(total)
}

// ---------------------------------------------------------------------------
// Gemini CLI

const GEMINI_ANCHORS: &[&str] = &["Usage limit reached for "];
const GEMINI_RESET: &str = "Access resets at ";

const GEMINI_PATTERNS: &[MessagePattern] = &[MessagePattern {
    variant: Variant {
        id: "usage_limit_reached_v1",
        recognise: gemini_usage_limit,
        parse: parse_gemini_usage_limit,
    },
    versions: Versions::Any,
    anchor_id: "gemini_limit_lines",
}];

fn gemini_usage_limit(input: &MessageInput) -> bool {
    input.line.starts_with(GEMINI_ANCHORS[0])
}

/// The quota tier of a model as `/model`'s quota rows name it (the scope
/// the screen collector records, AL19): `all Pro models`, or a model id.
fn gemini_tier(model: &str) -> Option<(&'static str, &'static str)> {
    if model == "all Pro models" {
        return Some(("pro", "Pro"));
    }
    let model = model.to_ascii_lowercase();
    if !model.starts_with("gemini-") {
        return None;
    }
    if model.contains("flash-lite") {
        Some(("flash_lite", "Flash Lite"))
    } else if model.contains("flash") {
        Some(("flash", "Flash"))
    } else if model.contains("pro") {
        Some(("pro", "Pro"))
    } else {
        None
    }
}

fn parse_gemini_usage_limit(input: &MessageInput) -> Result<PatternReading, FieldClass> {
    let model = input.line[GEMINI_ANCHORS[0].len()..].trim().trim_end_matches('.');
    let (scope, label) = gemini_tier(model).ok_or(FieldClass::TypeMismatch)?;
    // The reset line follows only when the error carried a retry delay.
    let Some(reset) = input.following.iter().find_map(|line| line.strip_prefix(GEMINI_RESET))
    else {
        return Ok(PatternReading::NoReading);
    };
    let reset = reset.trim().trim_end_matches('.');
    let (clock, zone) = reset.rsplit_once(' ').ok_or(FieldClass::MissingField)?;
    let Some((offset, tz)) = placed_zone(zone, &input.clock) else {
        return Ok(PatternReading::NoReading);
    };
    let clock = parse_clock_12h(clock).ok_or(FieldClass::TypeMismatch)?;
    let reset_at_ms =
        next_clock_time(clock, input.clock.now_ms, offset).ok_or(FieldClass::TypeMismatch)?;
    let reset_at_ms = placed(reset_at_ms, offset, tz)?;
    // A time of day is at most a day ahead; the bound holds it to that.
    let reset_at_ms = bounded_reset(reset_at_ms, input.clock.now_ms, DAY_MS / 1_000)?;
    Ok(PatternReading::Window(MessageWindow {
        window_kind: WindowKind::Other,
        scope: scope.to_string(),
        label: Some(label.to_string()),
        reset_at_ms,
        reset_basis: ResetBasis::Absolute,
        window_seconds: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variants::{is_variant_id, matching_variants};

    /// 2026-10-24T10:00:00Z.
    const NOW_MS: i64 = 1_792_836_000_000;

    fn utc() -> MessageClock {
        MessageClock::utc(NOW_MS)
    }

    fn clock(offset: i32, zone: &str) -> MessageClock {
        MessageClock {
            now_ms: NOW_MS,
            utc_offset_minutes: offset,
            zone_name: Some(zone.to_string()),
        }
    }

    /// Unix milliseconds of a UTC civil time.
    fn at(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
        local_time_ms((year, month, day), (hour, minute), 0).expect("a valid date")
    }

    #[track_caller]
    fn limited(
        agent: AgentSoftware,
        version: Option<&str>,
        text: &str,
        clock: &MessageClock,
    ) -> (&'static str, MessageWindow) {
        match parse_agent_limit_message(agent, version, text, clock) {
            Some(AgentLimitMessage::Limited {
                variant, window, ..
            }) => (variant, window),
            other => panic!("{text:?} read as {other:?}"),
        }
    }

    #[track_caller]
    fn no_reading(agent: AgentSoftware, version: Option<&str>, text: &str, clock: &MessageClock) {
        assert!(
            matches!(
                parse_agent_limit_message(agent, version, text, clock),
                Some(AgentLimitMessage::NoReading { .. })
            ),
            "{text:?}"
        );
    }

    #[track_caller]
    fn drift(
        agent: AgentSoftware,
        version: Option<&str>,
        text: &str,
        clock: &MessageClock,
    ) -> VariantError {
        match parse_agent_limit_message(agent, version, text, clock) {
            Some(AgentLimitMessage::Drift { error, .. }) => error,
            other => panic!("{text:?} read as {other:?}"),
        }
    }

    /// The milestone's parser test: every agent's form maps to the expected
    /// window kind, status `limited` and reset, in the message's local zone
    /// where it is local; lines that mention a limit in code or prose
    /// produce nothing (the negative control).
    #[test]
    fn test_agent_limit_messages_parse_reset_times() {
        // Claude Code, the session window: a bare time is the next one.
        let (variant, window) = limited(
            AgentSoftware::Claude,
            Some("2.1.300"),
            "You've hit your session limit \u{b7} resets 3pm (UTC)",
            &utc(),
        );
        assert_eq!(variant, "hit_your_limit_v1");
        assert_eq!(window.window_kind, WindowKind::Rolling5h);
        assert_eq!(window.scope, "");
        assert_eq!(window.reset_at_ms, at(2026, 10, 24, 15, 0));
        assert_eq!(window.window_seconds, Some(FIVE_HOURS_SECONDS));
        // The weekly window in the agent's own zone (no daylight saving, so
        // the capture offset holds on the reset's day), with the TUI's
        // marker and a curly apostrophe.
        let (_, window) = limited(
            AgentSoftware::Claude,
            None,
            "\u{23bf}  You\u{2019}ve hit your weekly limit \u{b7} resets Oct 27, 3pm (Asia/Tokyo)",
            &clock(540, "Asia/Tokyo"),
        );
        assert_eq!(window.window_kind, WindowKind::Weekly);
        assert_eq!(window.scope, "");
        assert_eq!(window.reset_at_ms, at(2026, 10, 27, 6, 0), "15:00 JST");
        // A model-scoped weekly window, with the bundle's trailing suffix.
        let (_, window) = limited(
            AgentSoftware::Claude,
            None,
            "You've hit your Opus limit \u{b7} resets Oct 27, 3:30pm (UTC) \u{b7} progress saved",
            &utc(),
        );
        assert_eq!(
            (window.window_kind, window.scope.as_str()),
            (WindowKind::Weekly, "opus")
        );
        assert_eq!(window.label.as_deref(), Some("seven_day_opus"));
        assert_eq!(window.reset_at_ms, at(2026, 10, 27, 15, 30));

        // Codex 0.53 and later: a local clock time on the message's day. At
        // UTC-4, 10:00Z is 06:00 local, so 3:05 PM is 19:05Z today.
        let (variant, window) = limited(
            AgentSoftware::Codex,
            Some("0.60.1"),
            "You\u{2019}ve hit your usage limit. Try again at 3:05 PM.",
            &clock(-240, "America/New_York"),
        );
        assert_eq!(variant, "usage_limit_at_v2");
        assert_eq!(window.window_kind, WindowKind::Other);
        assert_eq!(window.scope, "");
        assert_eq!(window.reset_at_ms, at(2026, 10, 24, 19, 5));
        assert_eq!(window.reset_basis, ResetBasis::Absolute);
        // The other-day form, in the plan copy that ends "or try again at".
        let march = MessageClock {
            now_ms: at(2026, 3, 1, 12, 0),
            utc_offset_minutes: -300,
            zone_name: None,
        };
        let (_, window) = limited(
            AgentSoftware::Codex,
            None,
            "ERROR: You\u{2019}ve hit your usage limit. Upgrade to Pro \
             (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to \
             purchase more credits or try again at Mar 4th, 2026 3:05 PM.",
            &march,
        );
        assert_eq!(window.reset_at_ms, at(2026, 3, 4, 20, 5), "15:05 at UTC-5");
        // Codex before 0.53: a relative duration.
        let (variant, window) = limited(
            AgentSoftware::Codex,
            Some("codex-cli 0.52.0"),
            "You've hit your usage limit. Try again in 3 hours 32 minutes.",
            &utc(),
        );
        assert_eq!(variant, "usage_limit_in_v1");
        assert_eq!(window.reset_at_ms, NOW_MS + 3 * HOUR_MS + 32 * MINUTE_MS);
        assert_eq!(window.reset_basis, ResetBasis::Relative);

        // Gemini CLI: the quota-exceeded dialog, reset on the next line.
        let (variant, window) = limited(
            AgentSoftware::Gemini,
            None,
            "Usage limit reached for all Pro models.\nAccess resets at 3:05\u{202f}PM UTC.\n\
             /stats model for usage details\n/model to switch models.",
            &utc(),
        );
        assert_eq!(variant, "usage_limit_reached_v1");
        assert_eq!(
            (window.window_kind, window.scope.as_str()),
            (WindowKind::Other, "pro")
        );
        assert_eq!(window.reset_at_ms, at(2026, 10, 24, 15, 5));
        // A model id, in a zone abbreviation: 10:00Z is 03:00 PDT.
        let (_, window) = limited(
            AgentSoftware::Gemini,
            None,
            "Usage limit reached for gemini-2.5-flash.\nAccess resets at 9:30 AM PDT.",
            &clock(0, "Etc/UTC"),
        );
        assert_eq!(window.scope, "flash");
        assert_eq!(window.reset_at_ms, at(2026, 10, 24, 16, 30));
        // An explicit offset.
        let (_, window) = limited(
            AgentSoftware::Gemini,
            None,
            "Usage limit reached for gemini-2.5-flash-lite.\nAccess resets at 4:00 PM GMT+2.",
            &utc(),
        );
        assert_eq!(window.scope, "flash_lite");
        assert_eq!(window.reset_at_ms, at(2026, 10, 24, 14, 0));

        // Every reading is a limited agent_output observation, and nothing
        // else of the message.
        let observation = window.into_observation(
            "gemini:al19b-fixture",
            "gemini",
            "dev-al19b",
            NOW_MS,
            MessageSurface::GeminiCli,
        );
        assert_eq!(observation.values.status, WindowStatus::Limited);
        assert_eq!(observation.values.source, LimitSource::AgentOutput);
        assert_eq!(
            observation.values.limit_provider,
            LimitProvider::GoogleCodeAssist
        );
        assert_eq!(observation.values.used_percent, None);
        assert_eq!(
            observation.values.source_detail.as_deref(),
            Some("gemini-cli limit message")
        );

        // The negative control: limit wording in code, prose, quotations and
        // another agent's output is ordinary output.
        for (agent, text) in [
            (
                AgentSoftware::Claude,
                "if used >= limit { bail!(\"You've hit your session limit \u{b7} resets 3pm (UTC)\") }",
            ),
            (
                AgentSoftware::Claude,
                "> You've hit your session limit \u{b7} resets 3pm (UTC)",
            ),
            (
                AgentSoftware::Claude,
                "- You've hit your weekly limit \u{b7} resets Oct 27, 3pm (UTC)",
            ),
            (
                AgentSoftware::Claude,
                "The session limit resets at 3pm, so the job retries then.",
            ),
            (
                AgentSoftware::Codex,
                "// TODO: handle \"You\u{2019}ve hit your usage limit. Try again at 3:05 PM.\"",
            ),
            (
                AgentSoftware::Codex,
                "let limit = 5; // the usage limit resets; try again at 3:05 PM",
            ),
            (
                AgentSoftware::Codex,
                "You've hit your session limit \u{b7} resets 3pm (UTC)",
            ),
            (
                AgentSoftware::Gemini,
                "We are currently experiencing high demand for gemini-2.5-pro.\n\
                 Access resets at 3:05 PM UTC.",
            ),
            (
                AgentSoftware::Gemini,
                "    \"Usage limit reached for all Pro models.\",",
            ),
            (
                AgentSoftware::Grok,
                "You've hit your session limit \u{b7} resets 3pm (UTC)",
            ),
        ] {
            assert_eq!(
                parse_agent_limit_message(agent, None, text, &utc()),
                None,
                "{agent:?}: {text:?}"
            );
        }
    }

    #[test]
    fn known_messages_without_a_window_record_nothing() {
        // Claude Code: no reset sent, a spend or credit refusal, a zone the
        // clock cannot place.
        no_reading(
            AgentSoftware::Claude,
            None,
            "You've hit your session limit",
            &utc(),
        );
        no_reading(
            AgentSoftware::Claude,
            None,
            "You've hit your monthly spend limit.",
            &utc(),
        );
        no_reading(
            AgentSoftware::Claude,
            None,
            "You've hit your team's shared budget \u{b7} raise it at https://example.invalid/usage",
            &utc(),
        );
        no_reading(
            AgentSoftware::Claude,
            None,
            "You've hit your session limit \u{b7} resets 3pm (Fixture/Nowhere)",
            &clock(540, "Asia/Tokyo"),
        );
        // Codex: no reset, a per-model limit, a reset within the minute.
        no_reading(
            AgentSoftware::Codex,
            None,
            "You\u{2019}ve hit your usage limit. Try again later.",
            &utc(),
        );
        no_reading(
            AgentSoftware::Codex,
            None,
            "You\u{2019}ve hit your usage limit for gpt-fixture-mini. Switch to another model \
             now, or try again at 3:05 PM.",
            &utc(),
        );
        no_reading(
            AgentSoftware::Codex,
            Some("0.40.0"),
            "You've hit your usage limit. Try again in less than a minute.",
            &utc(),
        );
        // Gemini CLI: no retry delay, or a zone it cannot place.
        no_reading(
            AgentSoftware::Gemini,
            None,
            "Usage limit reached for all Pro models.\n/stats model for usage details",
            &utc(),
        );
        no_reading(
            AgentSoftware::Gemini,
            None,
            "Usage limit reached for all Pro models.\nAccess resets at 3:05 PM XST.",
            &utc(),
        );
    }

    #[test]
    fn an_anchored_message_that_does_not_parse_is_drift_of_identifiers_only() {
        let secret = "al19b-secret-marker";
        // A reset this pattern cannot read.
        let error = drift(
            AgentSoftware::Claude,
            None,
            &format!("You've hit your session limit \u{b7} resets {secret} (UTC)"),
            &utc(),
        );
        assert_eq!(
            error,
            VariantError::Parse {
                variant: "hit_your_limit_v1",
                class: FieldClass::TypeMismatch,
                field: None
            }
        );
        // A limit name the bundle did not have.
        drift(
            AgentSoftware::Claude,
            None,
            "You've hit your quarterly limit \u{b7} resets Oct 27, 3pm (UTC)",
            &utc(),
        );
        // The relative form from a version that prints the absolute one.
        let error = drift(
            AgentSoftware::Codex,
            Some("0.60.0"),
            "You've hit your usage limit. Try again in 3 hours.",
            &utc(),
        );
        assert_eq!(error, VariantError::UnknownVariant { matched: vec![] });
        // A Codex date that is not one.
        drift(
            AgentSoftware::Codex,
            None,
            "You\u{2019}ve hit your usage limit. Try again at Mar 4nd, 2026 3:05 PM.",
            &utc(),
        );
        // An unknown Gemini model tier.
        drift(
            AgentSoftware::Gemini,
            None,
            "Usage limit reached for fixture-model.\nAccess resets at 3:05 PM UTC.",
            &utc(),
        );

        // The drift report names the surface, the pattern and its own path
        // segment, never the message.
        let message = parse_agent_limit_message(
            AgentSoftware::Claude,
            Some("2.1.300"),
            &format!("You've hit your session limit \u{b7} resets {secret} (UTC)"),
            &utc(),
        )
        .expect("an anchored line");
        assert!(!format!("{message:?}").contains(secret));
        let breakage = message.breakage().expect("a drift is reportable");
        assert_eq!(breakage.surface(), "anthropic.claude_code_limit_message");
        let event = breakage
            .event(LimitSource::AgentOutput, Some("2.1.300"))
            .expect("the surface and variant are registered");
        let json = String::from_utf8(event.to_json_bytes().expect("serialize")).expect("utf-8");
        assert!(!json.contains(secret), "{json}");
        assert!(json.contains("claude_limit_line"), "{json}");
        assert!(json.contains("hit_your_limit_v1"), "{json}");
        // A reading or a known message is not reportable.
        let reading = parse_agent_limit_message(
            AgentSoftware::Claude,
            None,
            "You've hit your session limit \u{b7} resets 3pm (UTC)",
            &utc(),
        )
        .expect("a reading");
        assert_eq!(reading.breakage(), None);
    }

    /// Review of milestone AL19b: a line the agent itself prints at line
    /// start (or a tool's output it repeats) reads like the agent's limit
    /// message. Such a forgery can only make the session's own account look
    /// limited, and the reset bound keeps that to what a real window could
    /// hold: a reset past the longest window the message names (plus an
    /// hour), or before the line, is drift and records nothing. As
    /// implemented, `resets Jan 5, 2030, 3pm (UTC)` held an account limited
    /// for years and AL9's wait-out with it.
    #[test]
    fn a_reset_no_real_window_reaches_is_out_of_range() {
        let out_of_range = |agent, version, text: &str, clock: &MessageClock| {
            assert!(
                matches!(
                    drift(agent, version, text, clock),
                    VariantError::Parse {
                        class: FieldClass::OutOfRange,
                        ..
                    }
                ),
                "{text:?}"
            );
        };
        // Claude Code: years ahead, a weekly reset past a week and an hour,
        // a session reset days ahead, a reset in a past year.
        for text in [
            "You've hit your weekly limit \u{b7} resets Jan 5, 2030, 3pm (UTC)",
            "You've hit your weekly limit \u{b7} resets Oct 31, 12pm (UTC)",
            "You've hit your session limit \u{b7} resets Oct 27, 3pm (UTC)",
            "You've hit your Opus limit \u{b7} resets Oct 27, 2025, 3pm (UTC)",
        ] {
            out_of_range(AgentSoftware::Claude, None, text, &utc());
        }
        // The edges: a week and an hour on, and the session window five
        // hours and an hour on, are still readings.
        let (_, window) = limited(
            AgentSoftware::Claude,
            None,
            "You've hit your weekly limit \u{b7} resets Oct 31, 11am (UTC)",
            &utc(),
        );
        assert_eq!(window.reset_at_ms, at(2026, 10, 31, 11, 0));
        limited(
            AgentSoftware::Claude,
            None,
            "You've hit your session limit \u{b7} resets 4pm (UTC)",
            &utc(),
        );
        // Codex: a relative reset of years, a dated one past a week, a dated
        // one in the past.
        out_of_range(
            AgentSoftware::Codex,
            Some("0.40.0"),
            "You've hit your usage limit. Try again in 9999 days.",
            &utc(),
        );
        out_of_range(
            AgentSoftware::Codex,
            Some("0.60.0"),
            "You\u{2019}ve hit your usage limit. Try again at Dec 4th, 2026 3:05 PM.",
            &utc(),
        );
        out_of_range(
            AgentSoftware::Codex,
            Some("0.60.0"),
            "You\u{2019}ve hit your usage limit. Try again at Oct 4th, 2026 3:05 PM.",
            &utc(),
        );
        limited(
            AgentSoftware::Codex,
            Some("0.40.0"),
            "You've hit your usage limit. Try again in 6 days 23 hours.",
            &utc(),
        );
    }

    /// Review of milestone AL19b: a reset days ahead may fall after a
    /// daylight-saving change, so the offset at the line's time misplaces it
    /// by an hour. US daylight time ends on 2026-11-01; a weekly reset
    /// printed on 2026-10-30 (EDT, UTC-4) for Nov 2 at 3pm is 20:00Z (EST,
    /// UTC-5). As implemented it read 19:00Z, an hour early, which shows the
    /// account available while it is still limited. A zone the message names
    /// is placed through the tz database (any IANA zone, not only the
    /// clock's), and so is a local time in the clock's zone.
    #[test]
    fn a_reset_after_a_daylight_saving_change_is_placed_at_that_days_offset() {
        let before_the_change = MessageClock {
            now_ms: at(2026, 10, 30, 12, 0),
            utc_offset_minutes: -240,
            zone_name: Some("America/New_York".to_string()),
        };
        let (_, window) = limited(
            AgentSoftware::Claude,
            None,
            "You've hit your weekly limit \u{b7} resets Nov 2, 3pm (America/New_York)",
            &before_the_change,
        );
        assert_eq!(window.reset_at_ms, at(2026, 11, 2, 20, 0), "3pm EST");
        // Codex's dated form, in the agent's own zone.
        let (_, window) = limited(
            AgentSoftware::Codex,
            Some("0.60.0"),
            "You\u{2019}ve hit your usage limit. Try again at Nov 2nd, 2026 3:05 PM.",
            &before_the_change,
        );
        assert_eq!(window.reset_at_ms, at(2026, 11, 2, 20, 5), "3:05 PM EST");
        // A zone the clock is not in: Lisbon (WET, UTC+0 after Oct 25) from
        // a Tokyo clock.
        let (_, window) = limited(
            AgentSoftware::Claude,
            None,
            "You've hit your session limit \u{b7} resets 3pm (Europe/Lisbon)",
            &clock(540, "Asia/Tokyo"),
        );
        assert_eq!(window.reset_at_ms, at(2026, 10, 24, 14, 0), "3pm WEST");
        // The repeated hour of the change is its later instant: 1:30am on
        // Nov 1 is 05:30Z (EDT) and 06:30Z (EST); the later one.
        let night = MessageClock {
            now_ms: at(2026, 11, 1, 4, 0),
            utc_offset_minutes: -240,
            zone_name: Some("America/New_York".to_string()),
        };
        let (_, window) = limited(
            AgentSoftware::Claude,
            None,
            "You've hit your session limit \u{b7} resets 1:30am (America/New_York)",
            &night,
        );
        assert_eq!(window.reset_at_ms, at(2026, 11, 1, 6, 30));
    }

    #[test]
    fn every_pattern_is_registered_and_the_patterns_are_disjoint() {
        for surface in MessageSurface::ALL {
            let spec = ah_breakage_report::registry::ACCOUNT_LIMITS
                .surfaces
                .iter()
                .find(|spec| spec.id == surface.id())
                .unwrap_or_else(|| panic!("{} is not registered", surface.id()));
            assert_eq!(spec.collection_paths, &["agent_output"]);
            assert_eq!(spec.provider, surface.limit_provider().as_str());
            let ids = surface.variant_ids();
            assert_eq!(spec.variants, ids.as_slice(), "{}", surface.id());
            for id in ids {
                assert!(is_variant_id(id), "{id}");
            }
            for anchor in surface.anchors() {
                assert!(may_hold_limit_message(anchor), "{anchor}");
            }
        }
        // Each Codex fixture matches exactly one pattern even when the version
        // is unknown and every pattern applies.
        let variants: Vec<_> = CODEX_PATTERNS
            .iter()
            .map(|pattern| Variant {
                id: pattern.variant.id,
                recognise: pattern.variant.recognise,
                parse: pattern.variant.parse,
            })
            .collect();
        for line in [
            "You\u{2019}ve hit your usage limit. Try again at 3:05 PM.",
            "You\u{2019}ve hit your usage limit. Try again later.",
            "You've hit your usage limit. Try again in 5 minutes.",
            "You\u{2019}ve hit your usage limit for gpt-fixture. Switch to another model now, \
             or try again at 3:05 PM.",
        ] {
            let input = MessageInput {
                line: line.to_string(),
                following: Vec::new(),
                clock: utc(),
            };
            assert_eq!(matching_variants(&variants, &input).len(), 1, "{line}");
        }
    }

    #[test]
    fn versions_and_durations_parse_strictly() {
        assert_eq!(parse_version("0.52.0"), Some((0, 52, 0)));
        assert_eq!(parse_version("codex-cli 0.53.1"), Some((0, 53, 1)));
        assert_eq!(parse_version("2.1.300 (Claude Code)"), Some((2, 1, 300)));
        assert_eq!(parse_version("latest"), None);
        assert_eq!(
            parse_codex_duration("2 days 3 hours 5 minutes"),
            Some(2 * DAY_MS + 3 * HOUR_MS + 5 * MINUTE_MS)
        );
        assert_eq!(parse_codex_duration("1 hour"), Some(HOUR_MS));
        assert_eq!(parse_codex_duration("1 hours"), None);
        assert_eq!(parse_codex_duration("5 minutes 2 hours"), None);
        assert_eq!(parse_codex_duration("soon"), None);
        assert_eq!(zone_offset("GMT+5:30", &utc()), Some(330));
        assert_eq!(zone_offset("GMT-3", &utc()), Some(-180));
        assert_eq!(zone_offset("GMT+15", &utc()), None);
        assert!(!may_hold_limit_message("cargo build: 3 warnings"));
    }
}
