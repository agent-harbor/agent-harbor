// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Animated tray icon: activity classification and rendering.
//!
//! Implements specs/Agent-Harbor-GUI.md, "Animated Tray Icon". The icon shows
//! the number of running agents as a badge and how the aggregate token rate
//! compares to the user's target through color, a "fill level" that drains
//! the AH constellation, and a slow breathing pulse.
//!
//! Everything here is a pure function of a [`TrayActivity`] snapshot and the
//! wall clock, ported from `electron-app/src/main/tray-activity.ts`, so it can
//! be tested and rendered into a gallery without a tray or a display.

use std::time::Duration;

use crate::tray::{RgbaColor, TrayIconImage};

/// One activity snapshot from the daemon's tray feed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrayActivity {
    /// Running agents that are not idling.
    pub active_agents: u32,
    /// Aggregate LLM token rate.
    pub tokens_per_sec: f64,
    /// User-configured target rate; `<= 0` disables grading.
    pub target_tokens_per_sec: f64,
    /// Unix milliseconds when `active_agents` last fell to 0.
    pub idle_since_ms: Option<u64>,
    /// Recent rate samples, oldest first.
    pub rate_history: Vec<f64>,
    /// Whether the counts cover the whole fleet rather than this machine.
    pub fleet: bool,
    /// A fleet feed fell back to local data. Tooltip only: it never changes
    /// the classification.
    pub degraded: bool,
    /// Per-machine breakdown of a fleet snapshot.
    pub executors: Vec<ExecutorActivity>,
}

/// One machine's share of a fleet snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecutorActivity {
    pub device_name: String,
    pub active_agents: u32,
    pub tokens_per_sec: f64,
    pub online: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityState {
    /// No agents for under [`IDLE_FRESH`]: did you mean to stop?
    IdleFresh,
    /// No agents for [`IDLE_FRESH`]..[`IDLE_CALM`]: winding down.
    IdleSettling,
    /// No agents for [`IDLE_CALM`] or longer, or unknown: quiet.
    IdleCalm,
    /// Agents running but producing no tokens.
    Stalled,
    /// Under 25% of target.
    Low,
    /// 25–75% of target.
    BelowTarget,
    /// 75–125% of target, or no target configured: calm.
    NearTarget,
    /// Over 125% of target.
    AboveTarget,
}

impl ActivityState {
    pub const ALL: [Self; 8] = [
        Self::IdleFresh,
        Self::IdleSettling,
        Self::IdleCalm,
        Self::Stalled,
        Self::Low,
        Self::BelowTarget,
        Self::NearTarget,
        Self::AboveTarget,
    ];

    pub fn color(self) -> RgbaColor {
        let rgb = match self {
            Self::IdleFresh => 0xf15a3a,
            Self::IdleSettling => 0xf59e0b,
            Self::IdleCalm => 0x9ca3af,
            Self::Stalled => 0xef4444,
            Self::Low => 0xf97316,
            Self::BelowTarget => 0xeab308,
            Self::NearTarget => 0x22c55e,
            Self::AboveTarget => 0x3b82f6,
        };
        rgb_color(rgb)
    }

    /// Breathing period; `None` is a static icon.
    pub fn period(self) -> Option<Duration> {
        let millis = match self {
            Self::IdleFresh => 1500,
            Self::IdleSettling => 2500,
            Self::IdleCalm | Self::NearTarget => return None,
            Self::Stalled => 1300,
            Self::Low => 1700,
            Self::BelowTarget => 2200,
            Self::AboveTarget => 3500,
        };
        Some(Duration::from_millis(millis))
    }

    /// Alpha at the dim trough of the pulse.
    pub fn pulse_depth(self) -> f64 {
        match self {
            Self::IdleFresh => 0.65,
            Self::IdleSettling => 0.85,
            Self::IdleCalm | Self::NearTarget => 1.0,
            Self::Stalled => 0.6,
            Self::Low => 0.7,
            Self::BelowTarget => 0.78,
            Self::AboveTarget => 0.85,
        }
    }
}

/// A rate below this counts as stalled while agents are active.
pub const STALLED_RATE_THRESHOLD: f64 = 1.0;
pub const IDLE_FRESH: Duration = Duration::from_secs(2 * 60);
pub const IDLE_CALM: Duration = Duration::from_secs(10 * 60);
/// Redraw rate while a pulsing state is showing.
pub const ANIMATION_FPS: u32 = 12;
/// Opacity of constellation rows above the fill line.
const PLOT_DIM_FLOOR: f64 = 0.3;
const ROW_COUNT: usize = 5;

/// Classify a snapshot at `now_ms` (Unix milliseconds).
pub fn classify_activity(activity: &TrayActivity, now_ms: u64) -> ActivityState {
    if activity.active_agents == 0 {
        // An unknown idle duration is calm: a missing field must never leave
        // an idle user looking at a permanent urgent icon.
        let Some(idle_since) = activity.idle_since_ms else {
            return ActivityState::IdleCalm;
        };
        let elapsed = Duration::from_millis(now_ms.saturating_sub(idle_since));
        return if elapsed < IDLE_FRESH {
            ActivityState::IdleFresh
        } else if elapsed < IDLE_CALM {
            ActivityState::IdleSettling
        } else {
            ActivityState::IdleCalm
        };
    }
    if activity.tokens_per_sec < STALLED_RATE_THRESHOLD {
        return ActivityState::Stalled;
    }
    if activity.target_tokens_per_sec <= 0.0 {
        return ActivityState::NearTarget;
    }
    let ratio = activity.tokens_per_sec / activity.target_tokens_per_sec;
    if ratio < 0.25 {
        ActivityState::Low
    } else if ratio < 0.75 {
        ActivityState::BelowTarget
    } else if ratio <= 1.25 {
        ActivityState::NearTarget
    } else {
        ActivityState::AboveTarget
    }
}

/// Cosine pulse: full brightness at phase 0 and 1, the state's depth at 0.5.
pub fn compute_alpha(state: ActivityState, phase: f64) -> f64 {
    if state.period().is_none() {
        return 1.0;
    }
    let t = (1.0 - (phase * std::f64::consts::TAU).cos()) / 2.0;
    1.0 - (1.0 - state.pulse_depth()) * t
}

/// Animation phase in `[0, 1)` for `elapsed` time into the state's pulse.
pub fn compute_phase(state: ActivityState, elapsed: Duration) -> f64 {
    match state.period() {
        Some(period) => (elapsed.as_secs_f64() % period.as_secs_f64()) / period.as_secs_f64(),
        None => 0.0,
    }
}

/// Badge text: none for 0, the digit for 1–9, `9+` beyond.
pub fn format_badge(count: u32) -> Option<String> {
    match count {
        0 => None,
        1..=9 => Some(count.to_string()),
        _ => Some("9+".to_owned()),
    }
}

/// Compact rate for the tooltip, e.g. 1234 → `1.2k`.
pub fn format_rate(tokens_per_sec: f64) -> String {
    if tokens_per_sec < 1.0 {
        return "0".to_owned();
    }
    if tokens_per_sec < 1000.0 {
        return format!("{}", tokens_per_sec.round());
    }
    let thousands = format!("{:.1}", tokens_per_sec / 1000.0);
    format!("{}k", thousands.trim_end_matches(".0"))
}

pub fn format_tooltip(activity: &TrayActivity, state: ActivityState) -> String {
    let suffix = fleet_suffix(activity);
    match state {
        ActivityState::IdleFresh => {
            format!("Agent Harbor — Idle (no agents running — start something?){suffix}")
        }
        ActivityState::IdleSettling => format!("Agent Harbor — Idle (winding down){suffix}"),
        ActivityState::IdleCalm => format!("Agent Harbor — Idle (no active agents){suffix}"),
        ActivityState::Stalled => format!(
            "Agent Harbor — {} active · stalled (no token activity){suffix}",
            activity.active_agents
        ),
        _ => {
            let target = if activity.target_tokens_per_sec > 0.0 {
                format!(
                    " · {}% of target",
                    (activity.tokens_per_sec / activity.target_tokens_per_sec * 100.0).round()
                )
            } else {
                String::new()
            };
            format!(
                "Agent Harbor — {} active · {} tok/s{target}{suffix}",
                activity.active_agents,
                format_rate(activity.tokens_per_sec)
            )
        }
    }
}

/// What the tooltip adds for a fleet snapshot: its breadth, and a fallback
/// disclosure when the fleet feed degraded to local data.
pub fn fleet_suffix(activity: &TrayActivity) -> String {
    let mut suffix = String::new();
    if activity.fleet {
        let machines = activity.executors.len();
        if machines == 1 {
            suffix.push_str(" · across 1 machine");
        } else {
            suffix.push_str(&format!(" · across {machines} machines"));
        }
    }
    if activity.degraded {
        suffix.push_str(" · showing this machine only (fleet reporting unavailable)");
    }
    suffix
}

/// One read-only row of the tray menu's fleet section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetMenuRow {
    pub label: String,
    /// False for the heading and for offline machines, which show dimmed.
    pub enabled: bool,
    pub device_name: Option<String>,
}

/// The fleet section of the tray menu; empty for a local snapshot.
pub fn fleet_menu_section(activity: &TrayActivity) -> Vec<FleetMenuRow> {
    if !activity.fleet || activity.executors.is_empty() {
        return Vec::new();
    }
    let count = activity.executors.len();
    let mut rows = vec![FleetMenuRow {
        label: if count == 1 {
            "Fleet — 1 machine".to_owned()
        } else {
            format!("Fleet — {count} machines")
        },
        enabled: false,
        device_name: None,
    }];
    for executor in &activity.executors {
        let agents = if executor.active_agents == 1 {
            "1 agent".to_owned()
        } else {
            format!("{} agents", executor.active_agents)
        };
        let offline = if executor.online { "" } else { " (offline)" };
        rows.push(FleetMenuRow {
            label: format!("{} — {agents}{offline}", executor.device_name),
            enabled: executor.online,
            device_name: Some(executor.device_name.clone()),
        });
    }
    rows
}

/// How full the constellation is: `rate / target` clamped to `[0, 1]`, 0 when
/// idle, and `None` (every dot lit) without a target.
pub fn compute_fill_level(activity: &TrayActivity) -> Option<f64> {
    if activity.target_tokens_per_sec <= 0.0 || activity.target_tokens_per_sec.is_nan() {
        return None;
    }
    if activity.active_agents == 0 {
        return Some(0.0);
    }
    let rate = if activity.rate_history.len() >= 2 {
        let recent = &activity.rate_history[activity.rate_history.len().saturating_sub(8)..];
        recent.iter().sum::<f64>() / recent.len() as f64
    } else {
        activity.tokens_per_sec
    };
    Some((rate / activity.target_tokens_per_sec).clamp(0.0, 1.0))
}

/// Opacity of a constellation row for a fill level: rows at or below the
/// line are lit, rows a full row above it dim to `dim_floor`, and the row in
/// between tapers.
fn row_opacity(row: usize, fill_level: f64, dim_floor: f64) -> f64 {
    let row_from_bottom = (ROW_COUNT - 1 - row) as f64 / (ROW_COUNT - 1) as f64;
    let distance = row_from_bottom - fill_level;
    if distance <= 0.0 {
        return 1.0;
    }
    let taper = 1.0 / (ROW_COUNT - 1) as f64;
    if distance >= taper {
        return dim_floor;
    }
    1.0 - (1.0 - dim_floor) * (distance / taper)
}

/// The 13 constellation dots in `[-1, 1]` (+y down) with their row index.
const CONSTELLATION: [(f64, f64, usize); 13] = [
    (0.0, -0.82, 0),
    (-0.406, -0.406, 1),
    (0.0, -0.406, 1),
    (0.406, -0.406, 1),
    (-0.82, 0.0, 2),
    (-0.406, 0.0, 2),
    (0.0, 0.0, 2),
    (0.406, 0.0, 2),
    (0.82, 0.0, 2),
    (-0.406, 0.406, 3),
    (0.0, 0.406, 3),
    (0.406, 0.406, 3),
    (0.0, 0.82, 4),
];
const DOT_RADIUS_RATIO: f64 = 23.5 / 130.5;
const BADGE_BODY: u32 = 0x0f172a;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    /// Square size in pixels. The spec's native size is 22; pass 44 for a
    /// Retina menu bar.
    pub size: u32,
    /// Animation phase in `[0, 1)`.
    pub phase: f64,
    /// Paint every dot this color (macOS menu bar convention); the badge
    /// keeps its own colors.
    pub monochrome: Option<RgbaColor>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            size: 22,
            phase: 0.0,
            monochrome: None,
        }
    }
}

/// Render the activity icon as RGBA.
pub fn render_activity_icon(
    activity: &TrayActivity,
    state: ActivityState,
    options: RenderOptions,
) -> TrayIconImage {
    let size = options.size;
    let mut canvas = Canvas::new(size);
    let scale = f64::from(size) / 22.0;
    let dot_color = options.monochrome.unwrap_or_else(|| state.color());
    let pulse = compute_alpha(state, options.phase);
    let fill_level = compute_fill_level(activity);

    let padding = scale;
    let half_extent = f64::from(size) / 2.0 - padding;
    let radius = DOT_RADIUS_RATIO * half_extent;
    let center = f64::from(size) / 2.0;
    for (x, y, row) in CONSTELLATION {
        let row_alpha = fill_level.map_or(1.0, |fill| row_opacity(row, fill, PLOT_DIM_FLOOR));
        canvas.fill_circle(
            center + x * half_extent,
            center + y * half_extent,
            radius,
            dot_color,
            pulse * row_alpha,
        );
    }

    if let Some(badge) = format_badge(activity.active_agents) {
        let badge_size = (f64::from(size) * 0.6).round();
        let badge_radius = badge_size / 2.0;
        let badge_center = f64::from(size) - badge_radius - 0.5 * scale;
        canvas.fill_circle(
            badge_center,
            badge_center,
            badge_radius,
            rgb_color(0xffffff),
            1.0,
        );
        canvas.fill_circle(
            badge_center,
            badge_center,
            badge_radius - scale,
            rgb_color(BADGE_BODY),
            1.0,
        );
        canvas.draw_text(
            &badge,
            badge_center,
            badge_center,
            badge_size,
            rgb_color(0xffffff),
        );
    }

    canvas.into_image()
}

fn rgb_color(rgb: u32) -> RgbaColor {
    RgbaColor {
        r: (rgb >> 16) as u8,
        g: (rgb >> 8) as u8,
        b: rgb as u8,
        a: 0xff,
    }
}

/// Minimal anti-aliased RGBA canvas for tray glyphs.
struct Canvas {
    size: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(size: u32) -> Self {
        Self {
            size,
            rgba: vec![0; (size * size * 4) as usize],
        }
    }

    fn into_image(self) -> TrayIconImage {
        TrayIconImage {
            rgba: self.rgba,
            width: self.size,
            height: self.size,
        }
    }

    fn fill_circle(&mut self, cx: f64, cy: f64, radius: f64, color: RgbaColor, alpha: f64) {
        self.cover(
            |px, py| {
                let distance = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                (radius + 0.5 - distance).clamp(0.0, 1.0)
            },
            color,
            alpha,
        );
    }

    /// Draw `text` (digits and `+`) centered on `(cx, cy)` inside a badge of
    /// `badge_size` pixels, as stroked glyphs.
    fn draw_text(&mut self, text: &str, cx: f64, cy: f64, badge_size: f64, color: RgbaColor) {
        let glyphs = text.chars().filter_map(glyph_strokes).collect::<Vec<_>>();
        if glyphs.is_empty() {
            return;
        }
        // Two glyphs ("9+") share the badge, so each is smaller.
        let height = badge_size * if glyphs.len() > 1 { 0.44 } else { 0.56 };
        let width = height * GLYPH_ASPECT;
        let gap = height * 0.08;
        let total = width * glyphs.len() as f64 + gap * (glyphs.len() - 1) as f64;
        let stroke = (height * 0.17).max(0.9);
        let mut segments = Vec::new();
        for (index, strokes) in glyphs.iter().enumerate() {
            let left = cx - total / 2.0 + index as f64 * (width + gap);
            let top = cy - height / 2.0;
            for polyline in strokes {
                for pair in polyline.windows(2) {
                    let to_px =
                        |(x, y): (f64, f64)| (left + x / GLYPH_WIDTH * width, top + y * height);
                    segments.push((to_px(pair[0]), to_px(pair[1])));
                }
            }
        }
        let half = stroke / 2.0;
        self.cover(
            |px, py| {
                let distance = segments
                    .iter()
                    .map(|&(a, b)| distance_to_segment(px, py, a, b))
                    .fold(f64::INFINITY, f64::min);
                (half + 0.5 - distance).clamp(0.0, 1.0)
            },
            color,
            1.0,
        );
    }

    fn cover(&mut self, coverage: impl Fn(f64, f64) -> f64, color: RgbaColor, alpha: f64) {
        for y in 0..self.size {
            for x in 0..self.size {
                let amount = coverage(f64::from(x) + 0.5, f64::from(y) + 0.5) * alpha;
                if amount > 0.0 {
                    self.blend(x, y, color, amount);
                }
            }
        }
    }

    fn blend(&mut self, x: u32, y: u32, color: RgbaColor, coverage: f64) {
        let offset = ((y * self.size + x) * 4) as usize;
        let src_alpha = (f64::from(color.a) / 255.0 * coverage).clamp(0.0, 1.0);
        let dst_alpha = f64::from(self.rgba[offset + 3]) / 255.0;
        let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);
        if out_alpha <= 0.0 {
            return;
        }
        for (channel, src) in [color.r, color.g, color.b].into_iter().enumerate() {
            let src = f64::from(src) / 255.0;
            let dst = f64::from(self.rgba[offset + channel]) / 255.0;
            let out = (src * src_alpha + dst * dst_alpha * (1.0 - src_alpha)) / out_alpha;
            self.rgba[offset + channel] = (out * 255.0).round() as u8;
        }
        self.rgba[offset + 3] = (out_alpha * 255.0).round() as u8;
    }
}

fn distance_to_segment(px: f64, py: f64, (ax, ay): (f64, f64), (bx, by): (f64, f64)) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq <= f64::EPSILON {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / length_sq).clamp(0.0, 1.0)
    };
    ((px - (ax + t * dx)).powi(2) + (py - (ay + t * dy)).powi(2)).sqrt()
}

/// Glyph box: x in `[0, GLYPH_WIDTH]`, y in `[0, 1]` downward.
const GLYPH_WIDTH: f64 = 0.6;
const GLYPH_ASPECT: f64 = 0.62;

/// Points along an elliptical arc; angles in degrees, 0 = right, 90 = down.
fn arc(cx: f64, cy: f64, rx: f64, ry: f64, from: f64, to: f64) -> Vec<(f64, f64)> {
    let steps = (((to - from).abs() / 15.0).ceil() as usize).max(2);
    (0..=steps)
        .map(|step| {
            let angle = (from + (to - from) * step as f64 / steps as f64).to_radians();
            (cx + rx * angle.cos(), cy + ry * angle.sin())
        })
        .collect()
}

fn joined(mut first: Vec<(f64, f64)>, rest: &[(f64, f64)]) -> Vec<(f64, f64)> {
    first.extend_from_slice(rest);
    first
}

/// Stroke outlines of the badge glyphs, as polylines.
fn glyph_strokes(ch: char) -> Option<Vec<Vec<(f64, f64)>>> {
    let strokes = match ch {
        '0' => vec![arc(0.3, 0.5, 0.25, 0.46, 0.0, 360.0)],
        '1' => vec![vec![(0.12, 0.22), (0.34, 0.04), (0.34, 0.96)]],
        '2' => vec![joined(
            arc(0.3, 0.29, 0.25, 0.25, 195.0, 395.0),
            &[(0.05, 0.96), (0.57, 0.96)],
        )],
        '3' => vec![
            arc(0.29, 0.27, 0.23, 0.23, 200.0, 450.0),
            arc(0.29, 0.73, 0.26, 0.24, 270.0, 520.0),
        ],
        '4' => vec![vec![(0.44, 0.96), (0.44, 0.04), (0.03, 0.68), (0.59, 0.68)]],
        '5' => vec![
            vec![(0.54, 0.04), (0.11, 0.04), (0.07, 0.47)],
            arc(0.3, 0.69, 0.26, 0.27, 220.0, 505.0),
        ],
        '6' => vec![
            arc(0.31, 0.7, 0.26, 0.26, 0.0, 360.0),
            vec![(0.05, 0.7), (0.08, 0.42), (0.2, 0.17), (0.44, 0.04)],
        ],
        '7' => vec![vec![(0.03, 0.04), (0.57, 0.04), (0.2, 0.96)]],
        '8' => vec![
            arc(0.3, 0.27, 0.21, 0.23, 0.0, 360.0),
            arc(0.3, 0.73, 0.26, 0.23, 0.0, 360.0),
        ],
        '9' => vec![
            arc(0.29, 0.3, 0.26, 0.26, 0.0, 360.0),
            vec![(0.55, 0.3), (0.52, 0.58), (0.4, 0.83), (0.16, 0.96)],
        ],
        '+' => vec![
            vec![(0.3, 0.22), (0.3, 0.78)],
            vec![(0.02, 0.5), (0.58, 0.5)],
        ],
        _ => return None,
    };
    Some(strokes)
}

/// Environment variable for `tray.animationEnabled`.
pub const TRAY_ANIMATION_ENV_VAR: &str = "AH_BACKGROUND_TRAY_ANIMATION";
/// Environment variable for `tray.targetTokensPerSec`.
pub const TRAY_TARGET_TOKENS_PER_SEC_ENV_VAR: &str = "AH_BACKGROUND_TRAY_TARGET_TOKENS_PER_SEC";

/// The user's tray settings (specs/Agent-Harbor-GUI.md, Animated Tray Icon
/// "Configuration").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TraySettings {
    /// `tray.animationEnabled`: false renders every state static.
    pub animation_enabled: bool,
    /// `tray.targetTokensPerSec`. `None` keeps the target each daemon
    /// snapshot carries; `Some(0.0)` turns grading off.
    pub target_tokens_per_sec: Option<f64>,
}

// The target is validated finite on parse, so equality is total.
impl Eq for TraySettings {}

impl Default for TraySettings {
    fn default() -> Self {
        Self {
            animation_enabled: true,
            target_tokens_per_sec: None,
        }
    }
}

impl TraySettings {
    /// Apply the configured target to a daemon snapshot.
    pub fn apply_to(&self, mut activity: TrayActivity) -> TrayActivity {
        if let Some(target) = self.target_tokens_per_sec {
            activity.target_tokens_per_sec = target;
        }
        activity
    }
}

/// Parse a `tray.targetTokensPerSec` value: a finite rate, `0` for none.
pub fn parse_target_tokens_per_sec(flag: &str, value: &str) -> anyhow::Result<f64> {
    let rate = value
        .trim()
        .parse::<f64>()
        .map_err(|_| anyhow::anyhow!("{flag} must be a number of tokens per second"))?;
    if !rate.is_finite() || rate < 0.0 {
        return Err(anyhow::anyhow!("{flag} must be zero or a positive rate"));
    }
    Ok(rate)
}

/// Which icon to draw and what the tray shows around it, as a function of
/// time. Owns no timer; the platform glue asks it for frames.
#[derive(Debug, Clone, Default)]
pub struct TrayAnimator {
    activity: Option<TrayActivity>,
    state: Option<ActivityState>,
    pulse_started_ms: u64,
    animation_enabled: bool,
}

/// One rendered tray frame.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayFrame {
    pub image: TrayIconImage,
    pub tooltip: String,
    /// When to draw the next frame; `None` while the icon is static.
    pub next_frame_in: Option<Duration>,
}

impl TrayAnimator {
    pub fn new(animation_enabled: bool) -> Self {
        Self {
            animation_enabled,
            ..Self::default()
        }
    }

    /// Take a new snapshot (`None` clears it). Returns true when the state
    /// changed, so the caller restarts its frame timer.
    pub fn set_activity(&mut self, activity: Option<TrayActivity>, now_ms: u64) -> bool {
        let state = activity.as_ref().map(|activity| classify_activity(activity, now_ms));
        self.activity = activity;
        self.update_state(state, now_ms)
    }

    pub fn activity(&self) -> Option<&TrayActivity> {
        self.activity.as_ref()
    }

    pub fn state(&self) -> Option<ActivityState> {
        self.state
    }

    /// Render the frame for `now_ms`, reclassifying first so idle decays
    /// on its own between snapshots. `None` without a snapshot.
    pub fn frame(&mut self, now_ms: u64, options: RenderOptions) -> Option<TrayFrame> {
        let activity = self.activity.clone()?;
        let state = classify_activity(&activity, now_ms);
        self.update_state(Some(state), now_ms);
        let animated = self.animation_enabled && state.period().is_some();
        let phase = if animated {
            compute_phase(
                state,
                Duration::from_millis(now_ms.saturating_sub(self.pulse_started_ms)),
            )
        } else {
            0.0
        };
        let next_frame_in = if animated {
            Some(Duration::from_millis(u64::from(1000 / ANIMATION_FPS)))
        } else {
            idle_decay_deadline(&activity, now_ms)
        };
        Some(TrayFrame {
            image: render_activity_icon(&activity, state, RenderOptions { phase, ..options }),
            tooltip: format_tooltip(&activity, state),
            next_frame_in,
        })
    }

    fn update_state(&mut self, state: Option<ActivityState>, now_ms: u64) -> bool {
        if state == self.state {
            return false;
        }
        self.state = state;
        // A new state's pulse starts at full brightness.
        self.pulse_started_ms = now_ms;
        true
    }
}

/// A static idle icon still has to change when idle decays to the next
/// state; this is how long until that happens.
fn idle_decay_deadline(activity: &TrayActivity, now_ms: u64) -> Option<Duration> {
    if activity.active_agents > 0 {
        return None;
    }
    let elapsed = Duration::from_millis(now_ms.saturating_sub(activity.idle_since_ms?));
    [IDLE_FRESH, IDLE_CALM]
        .into_iter()
        .find(|threshold| elapsed < *threshold)
        .map(|threshold| threshold - elapsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn active(agents: u32, rate: f64, target: f64) -> TrayActivity {
        TrayActivity {
            active_agents: agents,
            tokens_per_sec: rate,
            target_tokens_per_sec: target,
            ..TrayActivity::default()
        }
    }

    fn idle_for(elapsed: Duration) -> TrayActivity {
        TrayActivity {
            idle_since_ms: Some(NOW - elapsed.as_millis() as u64),
            ..TrayActivity::default()
        }
    }

    #[test]
    fn classifies_rate_against_target() {
        assert_eq!(
            classify_activity(&active(2, 0.5, 100.0), NOW),
            ActivityState::Stalled
        );
        assert_eq!(
            classify_activity(&active(2, 20.0, 100.0), NOW),
            ActivityState::Low
        );
        assert_eq!(
            classify_activity(&active(2, 25.0, 100.0), NOW),
            ActivityState::BelowTarget
        );
        assert_eq!(
            classify_activity(&active(2, 75.0, 100.0), NOW),
            ActivityState::NearTarget
        );
        assert_eq!(
            classify_activity(&active(2, 125.0, 100.0), NOW),
            ActivityState::NearTarget
        );
        assert_eq!(
            classify_activity(&active(2, 126.0, 100.0), NOW),
            ActivityState::AboveTarget
        );
        assert_eq!(
            classify_activity(&active(2, 500.0, 0.0), NOW),
            ActivityState::NearTarget
        );
    }

    #[test]
    fn idle_decays_from_fresh_to_calm_and_unknown_idle_is_calm() {
        assert_eq!(
            classify_activity(&idle_for(Duration::from_secs(10)), NOW),
            ActivityState::IdleFresh
        );
        assert_eq!(
            classify_activity(&idle_for(IDLE_FRESH), NOW),
            ActivityState::IdleSettling
        );
        assert_eq!(
            classify_activity(&idle_for(IDLE_CALM - Duration::from_millis(1)), NOW),
            ActivityState::IdleSettling
        );
        assert_eq!(
            classify_activity(&idle_for(IDLE_CALM), NOW),
            ActivityState::IdleCalm
        );
        assert_eq!(
            classify_activity(&TrayActivity::default(), NOW),
            ActivityState::IdleCalm
        );
    }

    #[test]
    fn degraded_fleet_never_changes_the_classification() {
        let mut activity = active(3, 90.0, 100.0);
        let local = classify_activity(&activity, NOW);
        activity.fleet = true;
        activity.degraded = true;
        assert_eq!(classify_activity(&activity, NOW), local);
    }

    #[test]
    fn pulses_are_slow_shallow_and_static_when_calm() {
        for state in ActivityState::ALL {
            if let Some(period) = state.period() {
                assert!(period >= Duration::from_millis(1300), "{state:?}");
            }
            assert!(state.pulse_depth() >= 0.6, "{state:?}");
            assert_eq!(compute_alpha(state, 0.0), 1.0);
        }
        assert_eq!(ActivityState::NearTarget.period(), None);
        assert_eq!(ActivityState::IdleCalm.period(), None);
        assert!((compute_alpha(ActivityState::Stalled, 0.5) - 0.6).abs() < 1e-9);
        assert_eq!(compute_alpha(ActivityState::NearTarget, 0.5), 1.0);
    }

    #[test]
    fn formats_badges_rates_and_tooltips() {
        assert_eq!(format_badge(0), None);
        assert_eq!(format_badge(7).as_deref(), Some("7"));
        assert_eq!(format_badge(12).as_deref(), Some("9+"));
        assert_eq!(format_rate(0.4), "0");
        assert_eq!(format_rate(512.4), "512");
        assert_eq!(format_rate(1234.0), "1.2k");
        assert_eq!(format_rate(2000.0), "2k");

        let activity = active(3, 1200.0, 1538.0);
        let state = classify_activity(&activity, NOW);
        assert_eq!(
            format_tooltip(&activity, state),
            "Agent Harbor — 3 active · 1.2k tok/s · 78% of target"
        );
        assert_eq!(
            format_tooltip(&active(3, 1200.0, 0.0), ActivityState::NearTarget),
            "Agent Harbor — 3 active · 1.2k tok/s"
        );
        assert_eq!(
            format_tooltip(&active(3, 0.0, 100.0), ActivityState::Stalled),
            "Agent Harbor — 3 active · stalled (no token activity)"
        );
        assert_eq!(
            format_tooltip(&idle_for(Duration::from_secs(1)), ActivityState::IdleFresh),
            "Agent Harbor — Idle (no agents running — start something?)"
        );
    }

    #[test]
    fn fleet_snapshots_name_their_breadth_and_list_machines() {
        let mut activity = active(12, 3400.0, 3864.0);
        activity.fleet = true;
        activity.executors = vec![
            ExecutorActivity {
                device_name: "laptop".to_owned(),
                active_agents: 1,
                tokens_per_sec: 300.0,
                online: true,
            },
            ExecutorActivity {
                device_name: "builder".to_owned(),
                active_agents: 11,
                tokens_per_sec: 3100.0,
                online: false,
            },
        ];
        assert_eq!(
            format_tooltip(&activity, ActivityState::NearTarget),
            "Agent Harbor — 12 active · 3.4k tok/s · 88% of target · across 2 machines"
        );
        activity.degraded = true;
        assert!(
            format_tooltip(&activity, ActivityState::NearTarget)
                .ends_with("showing this machine only (fleet reporting unavailable)")
        );

        let rows = fleet_menu_section(&activity);
        assert_eq!(rows[0].label, "Fleet — 2 machines");
        assert!(!rows[0].enabled);
        assert_eq!(rows[1].label, "laptop — 1 agent");
        assert!(rows[1].enabled);
        assert_eq!(rows[2].label, "builder — 11 agents (offline)");
        assert!(!rows[2].enabled);
        assert!(fleet_menu_section(&active(1, 10.0, 0.0)).is_empty());
    }

    #[test]
    fn fill_level_follows_rate_history_and_target() {
        assert_eq!(compute_fill_level(&active(2, 50.0, 0.0)), None);
        assert_eq!(
            compute_fill_level(&idle_for(Duration::from_secs(1))).map(|_| ()),
            None
        );
        let mut idle = idle_for(Duration::from_secs(1));
        idle.target_tokens_per_sec = 100.0;
        idle.tokens_per_sec = 80.0;
        assert_eq!(compute_fill_level(&idle), Some(0.0));
        assert_eq!(compute_fill_level(&active(2, 50.0, 100.0)), Some(0.5));
        assert_eq!(compute_fill_level(&active(2, 500.0, 100.0)), Some(1.0));
        let mut history = active(2, 0.0, 100.0);
        history.rate_history = vec![1000.0, 20.0, 40.0, 60.0, 20.0, 40.0, 60.0, 20.0, 40.0];
        assert!((compute_fill_level(&history).unwrap() - 0.375).abs() < 1e-9);

        assert_eq!(row_opacity(4, 0.0, 0.3), 1.0);
        assert_eq!(row_opacity(0, 0.0, 0.3), 0.3);
        assert_eq!(row_opacity(0, 1.0, 0.3), 1.0);
        let taper = row_opacity(2, 0.375, 0.3);
        assert!(taper > 0.3 && taper < 1.0);
    }

    fn alpha_at(image: &TrayIconImage, x: u32, y: u32) -> u8 {
        image.rgba[((y * image.width + x) * 4 + 3) as usize]
    }

    fn pixel(image: &TrayIconImage, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * image.width + x) * 4) as usize;
        image.rgba[offset..offset + 4].try_into().expect("rgba pixel")
    }

    #[test]
    fn renders_dots_in_state_or_monochrome_color_with_fill_dimming() {
        let full = render_activity_icon(
            &active(0, 0.0, 0.0),
            ActivityState::NearTarget,
            RenderOptions::default(),
        );
        // Center dot is opaque green.
        assert_eq!(pixel(&full, 11, 11), [0x22, 0xc5, 0x5e, 0xff]);

        let half = render_activity_icon(
            &active(0, 0.0, 100.0),
            ActivityState::IdleCalm,
            RenderOptions::default(),
        );
        // Idle with a target is an empty container: the top dot dims, the
        // bottom row stays lit.
        let top = alpha_at(&half, 11, 2);
        let bottom = alpha_at(&half, 11, 19);
        assert!(top < 100 && bottom > 240, "top={top} bottom={bottom}");

        let mono = render_activity_icon(
            &active(0, 0.0, 0.0),
            ActivityState::Stalled,
            RenderOptions {
                monochrome: Some(RgbaColor::BLACK),
                ..RenderOptions::default()
            },
        );
        assert_eq!(&pixel(&mono, 11, 11)[..3], &[0, 0, 0]);
    }

    #[test]
    fn badge_appears_only_with_agents_and_carries_a_glyph() {
        let none = render_activity_icon(
            &active(0, 0.0, 0.0),
            ActivityState::IdleCalm,
            RenderOptions::default(),
        );
        let three = render_activity_icon(
            &active(3, 50.0, 0.0),
            ActivityState::NearTarget,
            RenderOptions {
                size: 44,
                ..RenderOptions::default()
            },
        );
        // Inside the badge, clear of every constellation dot.
        let corner =
            |image: &TrayIconImage| pixel(image, image.width * 17 / 22, image.height * 18 / 22);
        assert_eq!(corner(&none)[3], 0);
        let badge_pixels = (three.width * 55 / 100..three.width)
            .flat_map(|x| (three.height * 55 / 100..three.height).map(move |y| (x, y)))
            .map(|(x, y)| pixel(&three, x, y))
            .collect::<Vec<_>>();
        assert!(
            badge_pixels.iter().any(|p| p[..3] == [0x0f, 0x17, 0x2a]),
            "badge body"
        );
        assert!(
            badge_pixels
                .iter()
                .any(|p| p[0] > 240 && p[1] > 240 && p[2] > 240 && p[3] > 240),
            "white glyph"
        );
        for ch in "0123456789+".chars() {
            assert!(glyph_strokes(ch).is_some(), "glyph {ch}");
        }
    }

    #[test]
    fn animator_reclassifies_idle_and_stops_frames_when_static() {
        let mut animator = TrayAnimator::new(true);
        assert!(animator.frame(NOW, RenderOptions::default()).is_none());

        let idle = TrayActivity {
            idle_since_ms: Some(NOW),
            ..TrayActivity::default()
        };
        assert!(animator.set_activity(Some(idle), NOW));
        let fresh = animator.frame(NOW, RenderOptions::default()).expect("frame");
        assert_eq!(animator.state(), Some(ActivityState::IdleFresh));
        assert_eq!(fresh.next_frame_in, Some(Duration::from_millis(83)));

        let later = NOW + IDLE_CALM.as_millis() as u64;
        let calm = animator.frame(later, RenderOptions::default()).expect("frame");
        assert_eq!(animator.state(), Some(ActivityState::IdleCalm));
        assert_eq!(calm.next_frame_in, None);
        assert_eq!(calm.tooltip, "Agent Harbor — Idle (no active agents)");

        let mut still = TrayAnimator::new(false);
        let settling = TrayActivity {
            idle_since_ms: Some(NOW - IDLE_FRESH.as_millis() as u64),
            ..TrayActivity::default()
        };
        still.set_activity(Some(settling), NOW);
        let frame = still.frame(NOW, RenderOptions::default()).expect("frame");
        // Animation off: no pulse frames, but the timer still fires when the
        // idle state decays.
        assert_eq!(frame.next_frame_in, Some(IDLE_CALM - IDLE_FRESH));
    }
}
