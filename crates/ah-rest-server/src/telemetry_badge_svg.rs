// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic telemetry badge renderer (`specs/Public-Telemetry-Badges.md`
//! § "SVG Visual Layout Specification", badge milestone M4).
//!
//! [`render_badge_svg`] turns a user's public rollup
//! ([`ah_analytics::PublicBadgeRollup`], already gated and redacted by the
//! user's settings) into a self-contained SVG document: the `880×232` full
//! card of two rows of four cards that `docs/assets/zah-telemetry.svg`
//! shows, or the `880×128` compact card of one row. It is a pure function of
//! its inputs written with the standard library alone — no template engine,
//! no font metrics, no clock, no hash-map iteration — so the same rollup and
//! request always give the same bytes, which is what makes the endpoint's
//! `ETag` stable and lets an edge cache or the GitHub image proxy keep it.
//!
//! **Escaping.** Every text node and attribute value that carries anything
//! but a literal of this module goes through [`escape_xml`], the `@handle`
//! and the badge URL included, so nothing a user typed can open an element,
//! an attribute or an entity. Characters XML 1.0 does not allow at all
//! (C0 controls other than tab, newline and carriage return) are dropped.
//!
//! **Numbers.** Token counts and line counts use compact SI suffixes
//! ([`format_si`]: `k`, `M`, `B`, three significant digits, truncated so a
//! value is never overstated); counts of things (runs, briefs, commits,
//! requests, tests) are grouped by thousands ([`format_grouped`]), as the
//! reference design shows them.
//!
//! **Private and unknown.** A category the user keeps private renders
//! [`PRIVATE_SLOT`] in its slot (§ "Per-Category Masking"); an unknown test
//! total is left out of Card 8's sub-label and a partial one is a lower bound
//! with a `+` (§ "Tracked Code & Tests"); neither ever renders `0 tests`.

use ah_analytics::{GitThroughputTotals, PublicBadgeRollup, PublicBadgeWindow};
use ah_domain_types::telemetry_badge::{BadgeTheme, BadgeWindow};

/// Width of every badge, in SVG user units and pixels.
pub const BADGE_WIDTH: u32 = 880;
/// Height of the full two-row card.
pub const FULL_HEIGHT: u32 = 232;
/// Height of the compact one-row card (`compact=true`).
pub const COMPACT_HEIGHT: u32 = 128;
/// What a slot of a category the user keeps private shows.
pub const PRIVATE_SLOT: &str = "\u{2014} (private)";
/// What a sub-label with nothing to list shows (no agent family or research
/// provider in the window).
const EMPTY_LIST: &str = "\u{2014}";
/// The longest sub-label a card shows, in characters, before it is cut with
/// an ellipsis: the longest the reference design sets in a 202-unit card
/// (`ChatGPT Pro · Gemini Deep Research`).
const SUB_LABEL_MAX_CHARS: usize = 34;

/// The sans-serif stack of titles and card labels.
const SANS: &str = "ui-sans-serif, system-ui, sans-serif";
/// The header title's sans-serif stack.
const TITLE_SANS: &str = "ui-sans-serif, system-ui, -apple-system, sans-serif";
/// The monospace stack of values and sub-labels.
const MONO: &str = "ui-monospace, SFMono-Regular, monospace";
/// The header subtitle's monospace stack.
const SUBTITLE_MONO: &str = "ui-monospace, SFMono-Regular, Menlo, monospace";

/// What one badge is rendered for, besides its numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadgeSvgRequest<'a> {
    /// The public handle, shown as `@<handle>`.
    pub handle: &'a str,
    /// The highlighted window (`window=`): on the full card its cards carry
    /// the accent outline; the compact card shows that window alone.
    pub window: BadgeWindow,
    /// The palette (`theme=`).
    pub theme: BadgeTheme,
    /// The one-row `880×128` layout (`compact=true`).
    pub compact: bool,
    /// The badge's own address as the header shows it, without a scheme
    /// (`agent-harbor.com/badges/users/<handle>/telemetry.svg`, or the bare
    /// path when the server knows no public address).
    pub badge_url: &'a str,
}

/// The colours of one theme.
struct Palette {
    background: [&'static str; 3],
    border: &'static str,
    accent: [&'static str; 3],
    indicator: &'static str,
    title: &'static str,
    subtitle: &'static str,
    card_fill: &'static str,
    card_stroke: &'static str,
    highlight_stroke: &'static str,
    label: &'static str,
    tokens_7d: &'static str,
    tokens_30d: &'static str,
    sessions: &'static str,
    research: &'static str,
    muted: &'static str,
    git_value: &'static str,
    git_sub: &'static str,
    codebase_sub: &'static str,
}

/// The `#0B0F19` slate palette of the reference design.
const DARK: Palette = Palette {
    background: ["#0B0F19", "#111827", "#0F172A"],
    border: "#1E293B",
    accent: ["#00F5D4", "#38BDF8", "#818CF8"],
    indicator: "#00F5D4",
    title: "#F8FAFC",
    subtitle: "#94A3B8",
    card_fill: "#0F172A",
    card_stroke: "#1E293B",
    highlight_stroke: "#00F5D4",
    label: "#94A3B8",
    tokens_7d: "#00F5D4",
    tokens_30d: "#38BDF8",
    sessions: "#A5B4FC",
    research: "#F472B6",
    muted: "#64748B",
    git_value: "#F8FAFC",
    git_sub: "#10B981",
    codebase_sub: "#38BDF8",
};

/// The `#F8FAFC` paper palette: the dark palette's roles on a light ground,
/// each colour a darker step of the same hue so it keeps its contrast.
const LIGHT: Palette = Palette {
    background: ["#F8FAFC", "#F1F5F9", "#E2E8F0"],
    border: "#CBD5E1",
    accent: ["#0284C7", "#0EA5E9", "#6366F1"],
    indicator: "#0284C7",
    title: "#0F172A",
    subtitle: "#475569",
    card_fill: "#FFFFFF",
    card_stroke: "#E2E8F0",
    highlight_stroke: "#0284C7",
    label: "#475569",
    tokens_7d: "#0284C7",
    tokens_30d: "#0369A1",
    sessions: "#4F46E5",
    research: "#DB2777",
    muted: "#64748B",
    git_value: "#0F172A",
    git_sub: "#059669",
    codebase_sub: "#0369A1",
};

fn palette(theme: BadgeTheme) -> &'static Palette {
    match theme {
        BadgeTheme::Dark => &DARK,
        BadgeTheme::Light => &LIGHT,
    }
}

/// Escape `text` for an XML text node or a double- or single-quoted
/// attribute value: `&`, `<`, `>`, `"` and `'` become entities, and the
/// characters XML 1.0 forbids (C0 controls but tab, newline and carriage
/// return; U+FFFE and U+FFFF) are dropped
/// (<https://www.w3.org/TR/xml/#charsets>).
pub fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\n' | '\r' => escaped.push(character),
            '\u{0}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {}
            _ => escaped.push(character),
        }
    }
    escaped
}

/// `value` grouped by thousands with commas: `4180` → `4,180`.
pub fn format_grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// `value` with a compact SI suffix: below 1,000 as is; otherwise in the
/// largest of `k` (10³), `M` (10⁶) and `B` (10⁹) it reaches, to three
/// significant digits, truncated (never rounded up, so a badge never
/// overstates and `999,999` is `999k`, not `1000k`) and without trailing
/// zeros: `772_000` → `772k`, `4_120_000` → `4.12M`, `1_400_000_000` →
/// `1.4B`. From a thousand billion up the billions are grouped (`1,234B`).
pub fn format_si(value: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "B"), (1_000_000, "M"), (1_000, "k")];
    for (scale, suffix) in UNITS {
        if value < scale {
            continue;
        }
        let whole = value / scale;
        if whole >= 1_000 {
            return format!("{}{suffix}", format_grouped(whole));
        }
        let decimals: u32 = match whole {
            0..=9 => 2,
            10..=99 => 1,
            _ => 0,
        };
        let factor = 10_u64.pow(decimals);
        // Exact in u128: value < 10^21 here, factor <= 100.
        let scaled = u128::from(value) * u128::from(factor) / u128::from(scale);
        let scaled = u64::try_from(scaled).unwrap_or(u64::MAX);
        let mut text = (scaled / factor).to_string();
        if decimals > 0 {
            let fraction = format!("{:0width$}", scaled % factor, width = decimals as usize);
            let fraction = fraction.trim_end_matches('0');
            if !fraction.is_empty() {
                text.push('.');
                text.push_str(fraction);
            }
        }
        text.push_str(suffix);
        return text;
    }
    value.to_string()
}

/// `count` and the noun in its number: `1 run`, `2 runs`.
fn counted(count: u64, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        format_grouped(count),
        if count == 1 { one } else { many }
    )
}

/// `text` cut to `max` characters, the last one an ellipsis when cut.
fn fit(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('\u{2026}');
    cut
}

/// The badge's name for a deep-research provider label of the rollup
/// (`ah_rest_api_contract::DeepResearchProvider::as_str`); an unknown label
/// is shown as recorded (escaped like every text).
fn provider_name(label: &str) -> &str {
    match label {
        "chatgpt_pro" => "ChatGPT Pro",
        "gemini_deep_research" => "Gemini Deep Research",
        "claude_research" => "Claude Research",
        "perplexity" => "Perplexity",
        "other" => "Other",
        other => other,
    }
}

/// `items` joined with ` · `, or [`EMPTY_LIST`] when there are none.
fn listed<'i>(items: impl IntoIterator<Item = &'i str>) -> String {
    let joined = items.into_iter().collect::<Vec<_>>().join(" \u{b7} ");
    if joined.is_empty() {
        EMPTY_LIST.to_string()
    } else {
        joined
    }
}

/// A window's long label (`7 DAYS`) and short label (`7D`).
fn window_labels(window: BadgeWindow) -> (&'static str, &'static str) {
    match window {
        BadgeWindow::Days7 => ("7 DAYS", "7D"),
        BadgeWindow::Days30 => ("30 DAYS", "30D"),
        BadgeWindow::Days90 => ("90 DAYS", "90D"),
    }
}

/// One card: a label, a value and a sub-label.
struct Card {
    width: u32,
    label: String,
    value: String,
    value_color: &'static str,
    sub: String,
    sub_color: &'static str,
    highlighted: bool,
}

/// The geometry of a row of cards.
struct RowStyle {
    top: u32,
    height: u32,
    value_size: &'static str,
    sub_size: &'static str,
    sub_y: u32,
}

const ROW_1: RowStyle = RowStyle {
    top: 48,
    height: 72,
    value_size: "20",
    sub_size: "10",
    sub_y: 62,
};

const ROW_2: RowStyle = RowStyle {
    top: 132,
    height: 76,
    value_size: "19",
    sub_size: "10.5",
    sub_y: 63,
};

/// The width of the `index`th card of a row: the last is two units wider,
/// filling the 820-unit row exactly with 10-unit gutters.
fn card_width(index: usize) -> u32 {
    if index == 3 { 204 } else { 202 }
}

/// Card value: the formatted value, or [`PRIVATE_SLOT`].
fn value_or_private<T>(value: Option<T>, format: impl FnOnce(T) -> String) -> String {
    value.map_or_else(|| PRIVATE_SLOT.to_string(), format)
}

/// A token total as a card value (`14.8B tokens`), or [`PRIVATE_SLOT`].
fn tokens_value(total: Option<u64>) -> String {
    value_or_private(total, |total| {
        format!(
            "{} {}",
            format_si(total),
            if total == 1 { "token" } else { "tokens" }
        )
    })
}

/// The tokens card of `window`, with the cached / input / output split.
fn tokens_card(
    totals: &PublicBadgeWindow,
    label: String,
    color: &'static str,
    palette: &Palette,
    highlighted: bool,
) -> Card {
    Card {
        width: 0,
        label,
        value: tokens_value(totals.tokens_total),
        value_color: color,
        sub: value_or_private(totals.token_breakdown, |split| {
            format!(
                "{} cached \u{b7} {} in \u{b7} {} out",
                format_si(split.cached),
                format_si(split.input),
                format_si(split.output)
            )
        }),
        sub_color: palette.muted,
        highlighted,
    }
}

/// The autonomous sessions card of `window`.
fn sessions_card(
    totals: &PublicBadgeWindow,
    label: String,
    palette: &Palette,
    highlighted: bool,
) -> Card {
    Card {
        width: 0,
        label,
        value: value_or_private(totals.autonomous_sessions, |runs| {
            counted(runs, "run", "runs")
        }),
        value_color: palette.sessions,
        sub: value_or_private(totals.prevented_halts, |halts| {
            counted(halts, "anti-halting recovery", "anti-halting recoveries")
        }),
        sub_color: palette.muted,
        highlighted,
    }
}

/// `<PR> PRs · +<add> / -<del> LOC`: the requests opened in the window and
/// the commits' line deltas.
fn git_sub_label(git: &GitThroughputTotals) -> String {
    format!(
        "{} \u{b7} +{} / -{} LOC",
        counted(git.pull_requests_opened, "PR", "PRs"),
        format_si(git.lines_added),
        format_si(git.lines_removed)
    )
}

/// The Git throughput card of a 7- or 30-day window.
fn git_card(
    git: Option<GitThroughputTotals>,
    label: String,
    palette: &Palette,
    highlighted: bool,
) -> Card {
    Card {
        width: 0,
        label,
        value: value_or_private(git, |git| counted(git.commits, "commit", "commits")),
        value_color: palette.git_value,
        sub: value_or_private(git, |git| git_sub_label(&git)),
        sub_color: palette.git_sub,
        highlighted,
    }
}

/// Card 8, tracked code and tests over the retention window.
fn codebase_card(rollup: &PublicBadgeRollup, palette: &Palette, highlighted: bool) -> Card {
    let codebase = rollup.codebase;
    Card {
        width: 0,
        label: "TRACKED CODE & TESTS".to_string(),
        value: value_or_private(codebase, |codebase| {
            format!("{}+ LOC", format_si(codebase.code_loc))
        }),
        value_color: palette.git_value,
        sub: value_or_private(codebase, |codebase| {
            let doc = format!("{} doc LOC", format_si(codebase.doc_loc));
            match codebase.tests {
                // Unknown: no repository reported a count. Never `0 tests`.
                None => doc,
                Some(tests) => format!(
                    "{doc} \u{b7} {}{} {}",
                    format_grouped(tests.count),
                    if tests.partial { "+" } else { "" },
                    if tests.count == 1 && !tests.partial {
                        "test"
                    } else {
                        "tests"
                    }
                ),
            }
        }),
        sub_color: palette.codebase_sub,
        highlighted,
    }
}

/// The eight cards of the full layout, row by row.
fn full_cards(request: &BadgeSvgRequest<'_>, rollup: &PublicBadgeRollup) -> [[Card; 4]; 2] {
    let palette = palette(request.theme);
    let (d7, d30, d90) = (&rollup.days_7, &rollup.days_30, &rollup.days_90);
    let lit = |window: BadgeWindow| request.window == window;
    let row_1 = [
        tokens_card(
            d7,
            "LLM TOKENS (7 DAYS)".into(),
            palette.tokens_7d,
            palette,
            lit(BadgeWindow::Days7),
        ),
        Card {
            width: 0,
            label: "LLM TOKENS (30 DAYS)".into(),
            value: tokens_value(d30.tokens_total),
            value_color: palette.tokens_30d,
            sub: value_or_private(d30.agent_families.as_ref(), |families| {
                listed(families.iter().map(String::as_str))
            }),
            sub_color: palette.muted,
            highlighted: lit(BadgeWindow::Days30),
        },
        sessions_card(
            d30,
            "AUTONOMOUS SESSIONS (30D)".into(),
            palette,
            lit(BadgeWindow::Days30),
        ),
        Card {
            width: 0,
            label: "WEB DEEP RESEARCH (30D)".into(),
            value: value_or_private(d30.deep_research_briefs, |briefs| {
                counted(briefs, "brief", "briefs")
            }),
            value_color: palette.research,
            sub: value_or_private(d30.deep_research_providers.as_ref(), |providers| {
                listed(providers.iter().map(|label| provider_name(label)))
            }),
            sub_color: palette.muted,
            highlighted: lit(BadgeWindow::Days30),
        },
    ];
    let row_2 = [
        git_card(
            d7.git,
            "GIT THROUGHPUT (7 DAYS)".into(),
            palette,
            lit(BadgeWindow::Days7),
        ),
        git_card(
            d30.git,
            "GIT THROUGHPUT (30 DAYS)".into(),
            palette,
            lit(BadgeWindow::Days30),
        ),
        Card {
            width: 0,
            label: "GIT THROUGHPUT (90 DAYS)".into(),
            value: value_or_private(d90.git, |git| counted(git.commits, "commit", "commits")),
            value_color: palette.git_value,
            // The 90-day average, rounded half up.
            sub: value_or_private(d90.git, |git| {
                let days = BadgeWindow::Days90.seconds()
                    / ah_domain_types::telemetry_badge::SECONDS_PER_DAY;
                let average = git.commits.saturating_add(days / 2) / days;
                format!("~{} commits/day sustained", format_grouped(average))
            }),
            sub_color: palette.muted,
            highlighted: lit(BadgeWindow::Days90),
        },
        codebase_card(rollup, palette, lit(BadgeWindow::Days90)),
    ];
    [row_1, row_2]
}

/// The four cards of the compact layout: the selected window's tokens,
/// sessions and Git throughput, and the tracked totals.
fn compact_cards(request: &BadgeSvgRequest<'_>, rollup: &PublicBadgeRollup) -> [Card; 4] {
    let palette = palette(request.theme);
    let totals = rollup.window(request.window);
    let (long, short) = window_labels(request.window);
    [
        tokens_card(
            totals,
            format!("LLM TOKENS ({long})"),
            palette.tokens_7d,
            palette,
            false,
        ),
        sessions_card(
            totals,
            format!("AUTONOMOUS SESSIONS ({short})"),
            palette,
            false,
        ),
        git_card(
            totals.git,
            format!("GIT THROUGHPUT ({long})"),
            palette,
            false,
        ),
        codebase_card(rollup, palette, false),
    ]
}

/// Write one row of cards.
fn write_row(
    svg: &mut String,
    row: &RowStyle,
    cards: &mut [Card; 4],
    palette: &Palette,
    comment: &str,
) {
    svg.push_str(&format!(
        "\n  <!-- {comment} -->\n  <g transform=\"translate(20, {})\">\n",
        row.top
    ));
    let mut x = 0;
    for (index, card) in cards.iter_mut().enumerate() {
        card.width = card_width(index);
        if index > 0 {
            svg.push('\n');
        }
        let stroke = if card.highlighted {
            format!("{}\" stroke-width=\"1.5", palette.highlight_stroke)
        } else {
            palette.card_stroke.to_string()
        };
        svg.push_str(&format!(
            "    <rect x=\"{x}\" y=\"0\" width=\"{}\" height=\"{}\" rx=\"9\" fill=\"{}\" stroke=\"{stroke}\" />\n",
            card.width, row.height, palette.card_fill
        ));
        let text_x = x + 14;
        svg.push_str(&format!(
            "    <text x=\"{text_x}\" y=\"21\" fill=\"{}\" font-family=\"{SANS}\" font-size=\"10.5\" font-weight=\"600\">{}</text>\n",
            palette.label,
            escape_xml(&card.label)
        ));
        svg.push_str(&format!(
            "    <text x=\"{text_x}\" y=\"45\" fill=\"{}\" font-family=\"{MONO}\" font-size=\"{}\" font-weight=\"700\">{}</text>\n",
            card.value_color,
            row.value_size,
            escape_xml(&card.value)
        ));
        svg.push_str(&format!(
            "    <text x=\"{text_x}\" y=\"{}\" fill=\"{}\" font-family=\"{MONO}\" font-size=\"{}\">{}</text>\n",
            row.sub_y,
            card.sub_color,
            row.sub_size,
            escape_xml(&fit(&card.sub, SUB_LABEL_MAX_CHARS))
        ));
        x += card.width + 10;
    }
    svg.push_str("  </g>\n");
}

/// Render `rollup` as the badge `request` asks for. Pure and deterministic:
/// equal inputs give equal bytes.
pub fn render_badge_svg(request: &BadgeSvgRequest<'_>, rollup: &PublicBadgeRollup) -> String {
    let palette = palette(request.theme);
    let height = if request.compact {
        COMPACT_HEIGHT
    } else {
        FULL_HEIGHT
    };
    let handle = escape_xml(request.handle);
    let (window_long, _) = window_labels(request.window);
    let mut svg = String::with_capacity(8 * 1024);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {BADGE_WIDTH} {height}\" width=\"{BADGE_WIDTH}\" height=\"{height}\" role=\"img\" aria-label=\"Agent Harbor Live Telemetry for @{handle}, {window} window\">\n",
        window = window_long.to_lowercase()
    ));
    svg.push_str(&format!(
        "  <title>Agent Harbor Live Telemetry for @{handle} ({})</title>\n",
        request.window.as_str()
    ));
    let [bg_0, bg_1, bg_2] = palette.background;
    let [accent_0, accent_1, accent_2] = palette.accent;
    svg.push_str(&format!(
        "  <defs>\n    <linearGradient id=\"bgGrad\" x1=\"0%\" y1=\"0%\" x2=\"100%\" y2=\"100%\">\n      <stop offset=\"0%\" stop-color=\"{bg_0}\" />\n      <stop offset=\"55%\" stop-color=\"{bg_1}\" />\n      <stop offset=\"100%\" stop-color=\"{bg_2}\" />\n    </linearGradient>\n    <linearGradient id=\"accentGrad\" x1=\"0%\" y1=\"0%\" x2=\"100%\" y2=\"0%\">\n      <stop offset=\"0%\" stop-color=\"{accent_0}\" />\n      <stop offset=\"50%\" stop-color=\"{accent_1}\" />\n      <stop offset=\"100%\" stop-color=\"{accent_2}\" />\n    </linearGradient>\n  </defs>\n\n"
    ));
    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"{}\" rx=\"14\" fill=\"url(#bgGrad)\" stroke=\"{}\" stroke-width=\"1.5\" />\n",
        BADGE_WIDTH - 2,
        height - 2,
        palette.border
    ));
    svg.push_str(&format!(
        "  <rect x=\"1\" y=\"1\" width=\"{}\" height=\"4\" rx=\"2\" fill=\"url(#accentGrad)\" />\n",
        BADGE_WIDTH - 2
    ));
    let subtitle = match (rollup.active_projects, rollup.active_repos) {
        (Some(projects), Some(repos)) => format!(
            "{} \u{b7} {} \u{b7} {}",
            counted(projects, "project", "projects"),
            counted(repos, "repo", "repos"),
            request.badge_url
        ),
        _ => request.badge_url.to_string(),
    };
    svg.push_str(&format!(
        "\n  <!-- Top Header -->\n  <circle cx=\"28\" cy=\"28\" r=\"5\" fill=\"{}\" />\n  <text x=\"42\" y=\"32\" fill=\"{}\" font-family=\"{TITLE_SANS}\" font-size=\"13.5\" font-weight=\"700\">AGENT HARBOR LIVE TELEMETRY \u{2014} @{handle}</text>\n  <text x=\"854\" y=\"32\" text-anchor=\"end\" fill=\"{}\" font-family=\"{SUBTITLE_MONO}\" font-size=\"11\">{}</text>\n",
        palette.indicator,
        palette.title,
        palette.subtitle,
        escape_xml(&subtitle)
    ));
    if request.compact {
        let mut cards = compact_cards(request, rollup);
        let comment = format!("{} window", request.window.as_str());
        write_row(&mut svg, &ROW_1, &mut cards, palette, &comment);
    } else {
        let [mut row_1, mut row_2] = full_cards(request, rollup);
        write_row(
            &mut svg,
            &ROW_1,
            &mut row_1,
            palette,
            "Row 1: Agent Execution & LLM Telemetry",
        );
        write_row(
            &mut svg,
            &ROW_2,
            &mut row_2,
            palette,
            "Row 2: Agent Harbor-Attributed Git Throughput",
        );
    }
    svg.push_str("</svg>\n");
    svg
}

/// The one body every unavailable badge gets (§ "Default-Off Gate"): a
/// disabled badge and a handle nobody holds answer with exactly these bytes,
/// whatever the query asked for, so the response does not tell them apart.
pub const UNAVAILABLE_SVG: &str = concat!(
    "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 880 128\" width=\"880\" height=\"128\" role=\"img\" aria-label=\"Telemetry badge unavailable\">\n",
    "  <title>Telemetry badge unavailable</title>\n",
    "  <rect x=\"1\" y=\"1\" width=\"878\" height=\"126\" rx=\"14\" fill=\"#1E293B\" stroke=\"#334155\" stroke-width=\"1.5\" />\n",
    "  <text x=\"440\" y=\"70\" text-anchor=\"middle\" fill=\"#CBD5E1\" font-family=\"ui-sans-serif, system-ui, sans-serif\" font-size=\"16\" font-weight=\"600\">Telemetry badge unavailable</text>\n",
    "</svg>\n"
);

#[cfg(test)]
mod tests {
    use super::*;
    use ah_analytics::{BadgeTestTotal, PublicCodebaseTotals, TokenTotals};

    #[test]
    fn si_suffixes_are_three_truncated_significant_digits() {
        let cases = [
            (0, "0"),
            (7, "7"),
            (999, "999"),
            (1_000, "1k"),
            (1_999, "1.99k"),
            (12_345, "12.3k"),
            (91_000, "91k"),
            (600_000, "600k"),
            (772_999, "772k"),
            (999_999, "999k"),
            (1_000_000, "1M"),
            (4_120_000, "4.12M"),
            (8_159_999, "8.15M"),
            (490_000_000, "490M"),
            (999_999_999, "999M"),
            (1_400_000_000, "1.4B"),
            (14_800_000_000, "14.8B"),
            (68_400_000_000, "68.4B"),
            (999_999_999_999, "999B"),
            (1_234_000_000_000, "1,234B"),
            (u64::MAX, "18,446,744,073B"),
        ];
        for (value, expected) in cases {
            assert_eq!(format_si(value), expected, "{value}");
        }
    }

    #[test]
    fn counts_are_grouped_by_thousands() {
        for (value, expected) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (4_180, "4,180"),
            (28_267, "28,267"),
            (1_234_567, "1,234,567"),
            (u64::MAX, "18,446,744,073,709,551,615"),
        ] {
            assert_eq!(format_grouped(value), expected);
        }
    }

    #[test]
    fn escaping_covers_markup_quotes_and_forbidden_characters() {
        assert_eq!(
            escape_xml("<script>&\"'</script>"),
            "&lt;script&gt;&amp;&quot;&apos;&lt;/script&gt;"
        );
        assert_eq!(escape_xml("a\u{0}b\u{1b}c\u{fffe}d\te"), "abcd\te");
        assert_eq!(escape_xml("caf\u{e9} \u{2014}"), "caf\u{e9} \u{2014}");
    }

    /// Every text node of `svg`, trimmed with inner whitespace collapsed, in
    /// document order.
    fn text_nodes(svg: &str) -> Vec<String> {
        let mut nodes = Vec::new();
        let mut rest = svg;
        while let Some(start) = rest.find("<text") {
            let open_end = rest[start..].find('>').expect("text tag end") + start + 1;
            let close = rest[open_end..].find("</text>").expect("text close") + open_end;
            nodes.push(rest[open_end..close].split_whitespace().collect::<Vec<_>>().join(" "));
            rest = &rest[close..];
        }
        nodes
    }

    /// The `x y width height` of every `<rect`, in document order.
    fn rects(svg: &str) -> Vec<String> {
        let attribute = |tag: &str, name: &str| {
            let key = format!(" {name}=\"");
            let start = tag.find(&key).expect("attribute") + key.len();
            tag[start..start + tag[start..].find('"').expect("quote")].to_string()
        };
        svg.split("<rect")
            .skip(1)
            .map(|tag| {
                let tag = &tag[..tag.find("/>").expect("rect end")];
                ["x", "y", "width", "height"].map(|name| attribute(tag, name)).join(" ")
            })
            .collect()
    }

    /// The numbers `docs/assets/zah-telemetry.svg` shows, every category on.
    fn reference_rollup() -> PublicBadgeRollup {
        let git = |commits, opened, added, removed| GitThroughputTotals {
            commits,
            lines_added: added,
            lines_removed: removed,
            pull_requests_opened: opened,
            pull_requests_merged: 0,
        };
        let window = |tokens: TokenTotals, git: GitThroughputTotals| PublicBadgeWindow {
            tokens_total: Some(tokens.total()),
            token_breakdown: Some(tokens),
            agent_families: Some(["Claude", "Codex", "Gemini", "Grok"].map(String::from).to_vec()),
            autonomous_sessions: Some(4_180),
            prevented_halts: Some(312),
            deep_research_briefs: Some(640),
            deep_research_providers: Some(vec![
                "chatgpt_pro".to_string(),
                "gemini_deep_research".to_string(),
            ]),
            git: Some(git),
        };
        PublicBadgeRollup {
            evaluated_at: 1_800_000_000,
            active_projects: Some(6),
            active_repos: Some(90),
            days_7: window(
                TokenTotals {
                    cached: 12_910_000_000,
                    input: 1_400_000_000,
                    output: 490_000_000,
                },
                git(2_536, 226, 772_000, 91_000),
            ),
            days_30: window(
                TokenTotals {
                    cached: 60_000_000_000,
                    input: 7_000_000_000,
                    output: 1_400_000_000,
                },
                git(13_859, 942, 4_120_000, 600_000),
            ),
            days_90: window(
                TokenTotals::default(),
                git(28_267, 3_000, 9_000_000, 1_000_000),
            ),
            codebase: Some(PublicCodebaseTotals {
                code_loc: 8_150_000,
                doc_loc: 4_470_000,
                tests: Some(BadgeTestTotal {
                    count: 58_337,
                    partial: false,
                }),
            }),
        }
    }

    fn request(window: BadgeWindow, theme: BadgeTheme, compact: bool) -> BadgeSvgRequest<'static> {
        BadgeSvgRequest {
            handle: "zah",
            window,
            theme,
            compact,
            badge_url: "agent-harbor.com/badges/users/zah/telemetry.svg",
        }
    }

    /// The full dark card of the reference numbers has the reference asset's
    /// geometry and text, node for node.
    #[test]
    fn the_full_card_matches_the_reference_asset() {
        let reference = include_str!("../../../docs/assets/zah-telemetry.svg");
        let rendered = render_badge_svg(
            &request(BadgeWindow::Days7, BadgeTheme::Dark, false),
            &reference_rollup(),
        );
        assert_eq!(text_nodes(&rendered), text_nodes(reference));
        assert_eq!(rects(&rendered), rects(reference));
        assert!(rendered.starts_with(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 880 232\" width=\"880\" height=\"232\""
        ));
        // Every colour of the reference is the dark palette's.
        for colour in [
            "#0B0F19", "#00F5D4", "#38BDF8", "#A5B4FC", "#F472B6", "#10B981",
        ] {
            assert!(rendered.contains(colour), "{colour}");
        }
    }

    #[test]
    fn rendering_is_deterministic_and_themes_differ() {
        let rollup = reference_rollup();
        for window in BadgeWindow::ALL {
            for compact in [false, true] {
                let dark = render_badge_svg(&request(window, BadgeTheme::Dark, compact), &rollup);
                let again = render_badge_svg(&request(window, BadgeTheme::Dark, compact), &rollup);
                let light = render_badge_svg(&request(window, BadgeTheme::Light, compact), &rollup);
                assert_eq!(dark, again);
                assert_ne!(dark, light);
                assert!(light.contains("#F8FAFC") && light.contains("#0284C7"));
                assert_eq!(
                    text_nodes(&dark),
                    text_nodes(&light),
                    "a theme changes colours only"
                );
            }
        }
    }

    /// The selected window's cards carry the accent outline on the full card.
    #[test]
    fn the_window_highlights_its_cards() {
        let rollup = reference_rollup();
        let highlighted = |window| {
            render_badge_svg(&request(window, BadgeTheme::Dark, false), &rollup)
                .matches("stroke=\"#00F5D4\" stroke-width=\"1.5\"")
                .count()
        };
        assert_eq!(highlighted(BadgeWindow::Days7), 2);
        assert_eq!(highlighted(BadgeWindow::Days30), 4);
        assert_eq!(highlighted(BadgeWindow::Days90), 2);
    }

    #[test]
    fn the_compact_card_is_one_row_of_the_selected_window() {
        let rollup = reference_rollup();
        let svg = render_badge_svg(
            &request(BadgeWindow::Days30, BadgeTheme::Light, true),
            &rollup,
        );
        assert!(svg.contains("viewBox=\"0 0 880 128\" width=\"880\" height=\"128\""));
        assert_eq!(
            rects(&svg).len(),
            6,
            "background, accent bar and four cards"
        );
        assert!(rects(&svg).iter().skip(2).all(|rect| rect.ends_with(" 72")));
        assert_eq!(
            text_nodes(&svg)[2..].to_vec(),
            [
                "LLM TOKENS (30 DAYS)",
                "68.4B tokens",
                "60B cached \u{b7} 7B in \u{b7} 1.4B out",
                "AUTONOMOUS SESSIONS (30D)",
                "4,180 runs",
                "312 anti-halting recoveries",
                "GIT THROUGHPUT (30 DAYS)",
                "13,859 commits",
                "942 PRs \u{b7} +4.12M / -600k LOC",
                "TRACKED CODE &amp; TESTS",
                "8.15M+ LOC",
                "4.47M doc LOC \u{b7} 58,337 tests",
            ]
        );
    }

    #[test]
    fn private_categories_render_the_private_slot_and_no_number() {
        let mut rollup = reference_rollup();
        rollup.active_projects = None;
        rollup.active_repos = None;
        rollup.codebase = None;
        for window in [&mut rollup.days_7, &mut rollup.days_30, &mut rollup.days_90] {
            *window = PublicBadgeWindow::default();
        }
        let svg = render_badge_svg(
            &request(BadgeWindow::Days7, BadgeTheme::Dark, false),
            &rollup,
        );
        let nodes = text_nodes(&svg);
        assert_eq!(nodes[1], "agent-harbor.com/badges/users/zah/telemetry.svg");
        // Each of the eight cards is a label, then a private value and a
        // private sub-label: no number of any category is shown.
        let cards: Vec<&[String]> = nodes[2..].chunks(3).collect();
        assert_eq!(cards.len(), 8);
        for card in cards {
            assert_eq!(&card[1..], [PRIVATE_SLOT, PRIVATE_SLOT], "{card:?}");
        }
    }

    #[test]
    fn unknown_and_partial_test_totals() {
        let mut rollup = reference_rollup();
        let card_8 = |rollup: &PublicBadgeRollup| {
            let svg = render_badge_svg(
                &request(BadgeWindow::Days7, BadgeTheme::Dark, false),
                rollup,
            );
            text_nodes(&svg).last().cloned().expect("card 8 sub-label")
        };
        let codebase = rollup.codebase.as_mut().expect("codebase");
        codebase.tests = None;
        assert_eq!(card_8(&rollup), "4.47M doc LOC");
        rollup.codebase.as_mut().expect("codebase").tests = Some(BadgeTestTotal {
            count: 1_204,
            partial: true,
        });
        assert_eq!(card_8(&rollup), "4.47M doc LOC \u{b7} 1,204+ tests");
        rollup.codebase.as_mut().expect("codebase").tests = Some(BadgeTestTotal {
            count: 0,
            partial: false,
        });
        assert_eq!(
            card_8(&rollup),
            "4.47M doc LOC \u{b7} 0 tests",
            "a reported 0 is a count"
        );
    }

    #[test]
    fn the_handle_and_url_are_escaped_everywhere() {
        let svg = render_badge_svg(
            &BadgeSvgRequest {
                handle: "a<b>&\"c'",
                window: BadgeWindow::Days7,
                theme: BadgeTheme::Dark,
                compact: false,
                badge_url: "x/<script>",
            },
            &reference_rollup(),
        );
        assert!(!svg.contains("<b>") && !svg.contains("<script>"));
        assert!(svg.contains("@a&lt;b&gt;&amp;&quot;c&apos;"));
        assert!(svg.contains("x/&lt;script&gt;"));
    }

    #[test]
    fn long_sub_labels_are_cut_with_an_ellipsis() {
        let mut rollup = reference_rollup();
        rollup.days_30.agent_families = Some(
            ["Claude Code", "Codex", "Gemini CLI", "Grok", "OpenCode"]
                .map(String::from)
                .to_vec(),
        );
        rollup.days_30.deep_research_providers = Some(Vec::new());
        let svg = render_badge_svg(
            &request(BadgeWindow::Days7, BadgeTheme::Dark, false),
            &rollup,
        );
        let nodes = text_nodes(&svg);
        let families = &nodes[7];
        assert_eq!(families.chars().count(), SUB_LABEL_MAX_CHARS);
        assert!(families.ends_with('\u{2026}'));
        assert_eq!(nodes[13], EMPTY_LIST);
    }

    #[test]
    fn the_unavailable_badge_is_one_constant_document() {
        assert!(UNAVAILABLE_SVG.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert_eq!(text_nodes(UNAVAILABLE_SVG), ["Telemetry badge unavailable"]);
    }
}
