// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified session-viewer status bar (footer) shared by the native
//! `SessionViewer` view (`view/session_viewer.rs`) and the Agent Activity view
//! (`view/agent_session_view.rs`).
//!
//! Both views render the *identical* spine so the footer is stable across a
//! runtime UI switch (Session-Viewer-UI-Extensions M2):
//!
//! ```text
//!  ⛨ N halts prevented • ◳ N changes recorded · S MB          Context: N%   <slot>
//! ```
//!
//! - **Left-docked** — the session-health indicators
//!   ([`SessionIndicatorsViewModel`]): prevented-halts and recorded-changes+disk.
//! - **Right-docked** — the live `Context: N%` token-usage metric, then the
//!   switch-affordance *slot* (the clickable "Switch to <Agent> TUI" label, the
//!   passive ` <Agent> (ACP) ` label, or nothing).
//!
//! View-specific overlays that replace this base state (the native
//! exit-confirmation prompt, the Activity search footer, the fork tooltip) are
//! handled by the callers; this module renders the default/base bar only.
//!
//! The vi-style `EDITING`/`SEARCH`/`NORMAL` mode text and the inline shortcut
//! chips (`F1 Dashboard  F2 Context  Alt+↑↓ Select  Ctrl+↑↓ Fork`) were removed
//! from the bar; the shortcuts now live in the `?` help modal.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view_model::session_indicators::SessionIndicatorsViewModel;

/// Single-column gutter kept on both edges of the footer (matches the Agent
/// Activity view's `CONTENT_MARGIN_X`).
pub const FOOTER_MARGIN_X: u16 = 1;

/// Threshold-based color for the `Context: N%` figure, shared with the context
/// sidebar's usage line:
/// - `< 80%` → normal text; `80–94%` → warning; `>= 95%` → error.
pub fn context_color(pct: u8, theme: &Theme) -> Color {
    if pct >= 95 {
        theme.error
    } else if pct >= 80 {
        theme.warning
    } else {
        theme.text
    }
}

/// Separator between the halts and changes segments.
const HEALTH_SEPARATOR: &str = " \u{2022} ";
/// Gap between the scroll indicator and `Context: N%`.
const SCROLL_GAP: &str = "   ";

/// How much of the health group a footer row shows, widest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HealthDetail {
    /// `⛨ N halts prevented • ◳ N changes recorded · S MB`.
    Full,
    /// `⛨ N • ◳ N · S MB`.
    Compact,
    /// `⛨ N • ◳ N`.
    CompactNoDisk,
    /// `⛨ N`.
    HaltsOnly,
    /// No health segment.
    Hidden,
}

impl HealthDetail {
    /// Every detail level, widest first: the order in which a narrow row gives
    /// the health group up.
    const NARROWING: [Self; 5] = [
        Self::Full,
        Self::Compact,
        Self::CompactNoDisk,
        Self::HaltsOnly,
        Self::Hidden,
    ];
}

/// The halts and changes labels of the health group at one [`HealthDetail`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct HealthGroup {
    halts: Option<String>,
    changes: Option<String>,
}

impl HealthGroup {
    fn new(indicators: &SessionIndicatorsViewModel, detail: HealthDetail) -> Self {
        let (halts, changes) = match detail {
            HealthDetail::Full => (
                Some(indicators.halts_label()),
                Some(indicators.changes_label()),
            ),
            HealthDetail::Compact => (
                Some(indicators.halts_label_compact()),
                Some(indicators.changes_label_compact(true)),
            ),
            HealthDetail::CompactNoDisk => (
                Some(indicators.halts_label_compact()),
                Some(indicators.changes_label_compact(false)),
            ),
            HealthDetail::HaltsOnly => (Some(indicators.halts_label_compact()), None),
            HealthDetail::Hidden => (None, None),
        };
        Self { halts, changes }
    }

    /// The widest health group whose display width is at most `max_width`
    /// (the hidden, zero-width group when nothing else fits).
    fn fit(indicators: &SessionIndicatorsViewModel, max_width: usize) -> Self {
        HealthDetail::NARROWING
            .iter()
            .map(|&detail| Self::new(indicators, detail))
            .find(|group| group.width() <= max_width)
            .unwrap_or_else(|| Self::new(indicators, HealthDetail::Hidden))
    }

    /// Display width of the group, separator included; 0 when hidden.
    fn width(&self) -> usize {
        match (&self.halts, &self.changes) {
            (Some(h), Some(c)) => h.width() + HEALTH_SEPARATOR.width() + c.width(),
            (Some(h), None) => h.width(),
            (None, Some(c)) => c.width(),
            (None, None) => 0,
        }
    }

    /// The group as styled spans, without a gutter: the halts in the success
    /// color once any halt was prevented (muted before), the separator in the
    /// border color and the changes in the text color.
    fn into_spans(
        self,
        indicators: &SessionIndicatorsViewModel,
        theme: &Theme,
    ) -> Vec<Span<'static>> {
        let halts_color = if indicators.halts_prevented > 0 {
            theme.success
        } else {
            theme.muted
        };
        let mut spans = Vec::new();
        if let Some(halts) = self.halts {
            spans.push(Span::styled(halts, Style::default().fg(halts_color)));
        }
        if let Some(changes) = self.changes {
            if !spans.is_empty() {
                spans.push(Span::styled(
                    HEALTH_SEPARATOR,
                    Style::default().fg(theme.border),
                ));
            }
            spans.push(Span::styled(changes, Style::default().fg(theme.text)));
        }
        spans
    }
}

/// The session-health group (halts, changes, disk) as styled spans, at the
/// widest detail whose display width is at most `max_width`: full labels, then
/// compact ones, then without the disk size, then halts only, then nothing
/// (`specs/Agent-Activity-TUI-PRD.md` § Footer, "When the row is too narrow").
///
/// For footer overlays that pair the health group with text of their own, such
/// as the native exit-confirmation prompt.
pub fn fitted_health_spans(
    indicators: &SessionIndicatorsViewModel,
    theme: &Theme,
    max_width: usize,
) -> Vec<Span<'static>> {
    HealthGroup::fit(indicators, max_width).into_spans(indicators, theme)
}

/// The segments the footer row shows at a given width. Built by
/// [`SpinePlan::fit`], which degrades the row by whole segments so that no
/// label is ever clipped mid-word (`specs/Agent-Activity-TUI-PRD.md` § Footer,
/// "When the row is too narrow").
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpinePlan {
    health: HealthGroup,
    scroll: Option<String>,
    /// `Context: N%` label and its percentage (for the threshold color).
    context: Option<(String, u8)>,
}

impl SpinePlan {
    fn new(
        indicators: &SessionIndicatorsViewModel,
        detail: HealthDetail,
        show_scroll: bool,
        context_percent: Option<u8>,
    ) -> Self {
        Self {
            health: HealthGroup::new(indicators, detail),
            scroll: indicators.scroll.filter(|_| show_scroll).map(|s| s.label()),
            context: context_percent.map(|pct| (format!("Context: {pct}%"), pct)),
        }
    }

    /// Display width of the row this plan renders: both gutters, the health
    /// group, a one-column gap when both groups are present, and the right group.
    fn width(&self) -> usize {
        let health = self.health.width();
        let right = self.scroll.as_ref().map_or(0, |s| s.width() + SCROLL_GAP.width())
            + self.context.as_ref().map_or(0, |(c, _)| c.width());
        let gap = usize::from(health > 0 && right > 0);
        2 * FOOTER_MARGIN_X as usize + health + gap + right
    }

    /// The widest plan that fits `width` columns. The row gives up, in order:
    /// the scroll indicator, the long labels (switching to compact `⛨ N` /
    /// `◳ N · S MB`), the disk size, the changes segment, the halts segment
    /// and finally `Context: N%` — each as a whole segment.
    fn fit(
        indicators: &SessionIndicatorsViewModel,
        context_percent: Option<u8>,
        width: usize,
    ) -> Self {
        const STEPS: [(HealthDetail, bool); 6] = [
            (HealthDetail::Full, true),
            (HealthDetail::Full, false),
            (HealthDetail::Compact, false),
            (HealthDetail::CompactNoDisk, false),
            (HealthDetail::HaltsOnly, false),
            (HealthDetail::Hidden, false),
        ];
        STEPS
            .iter()
            .map(|&(detail, scroll)| Self::new(indicators, detail, scroll, context_percent))
            .find(|plan| plan.width() <= width)
            .unwrap_or_else(|| Self::new(indicators, HealthDetail::Hidden, false, None))
    }
}

/// One segment docked at the right of the footer row, right of `Context: N%`:
/// the switch-affordance slot, or one of the live recorder's additions (the
/// inbox segment's `‹`, count and `›`, and the leader caption;
/// `specs/ah-agent-record.md` §6.0.5 LRK-AREQ5 and LRK-AREQ7). A segment is
/// drawn whole or not at all.
#[derive(Debug, Clone)]
pub struct DockedSegment<'a, K> {
    /// The text, drawn in `style` on the footer background.
    pub text: &'a str,
    pub style: Style,
    /// Blank columns kept right of the segment: the spacing before the next
    /// segment, or the right gutter after the last one.
    pub gap: u16,
    /// The hit zone the caller registers for the rect the text is drawn in;
    /// `None` for a passive segment.
    pub hit: Option<K>,
}

impl<'a, K> DockedSegment<'a, K> {
    /// The switch-affordance slot for `label`, followed by the right gutter:
    /// in the accent color when it is clickable (`hit` is set), muted when it
    /// is a passive label (the ACP session's ` <Agent> (ACP) `). `None` for an
    /// empty label (no slot).
    pub fn affordance_slot(label: &'a str, theme: &Theme, hit: Option<K>) -> Option<Self> {
        if label.is_empty() {
            return None;
        }
        let color = if hit.is_some() {
            theme.accent
        } else {
            theme.muted
        };
        Some(Self {
            text: label,
            style: Style::default().fg(color),
            gap: FOOTER_MARGIN_X,
            hit,
        })
    }

    /// Display columns the segment takes, its gap included.
    fn width(&self) -> usize {
        self.text.width() + usize::from(self.gap)
    }
}

/// The forms the right dock of the footer row may take, for
/// [`render_docked_status_bar`].
///
/// The row first tries each of `forms`, widest first, with every indicator,
/// the scroll position and `Context: N%` in full; the first that leaves them
/// room is drawn. Only when even the last form does not do the indicators
/// degrade, as [`SpinePlan::fit`] orders it, beside that last form. A row too
/// narrow for the last form with no indicator at all tries `fallbacks`, each
/// with fewer segments, in the order the row gives segments up; a row too
/// narrow for every one of them shows no dock, and the spine lays out in the
/// whole row (`specs/Agent-Activity-TUI-PRD.md` § Footer, "When the row is too
/// narrow").
#[derive(Debug, Clone)]
pub struct RightDock<'a, K> {
    /// Forms whose segments shorten, widest first; each lists its segments
    /// left to right.
    pub forms: Vec<Vec<DockedSegment<'a, K>>>,
    /// Forms with segments given up, for rows too narrow for the last of
    /// `forms`, in the order they are tried.
    pub fallbacks: Vec<Vec<DockedSegment<'a, K>>>,
}

/// Display columns a dock form takes, gaps included.
fn dock_width<K>(segments: &[DockedSegment<'_, K>]) -> usize {
    segments.iter().map(DockedSegment::width).sum()
}

/// The dock form and spine plan the footer row shows at `width` columns (see
/// [`RightDock`]).
fn plan_row<'d, 'a, K>(
    dock: &'d RightDock<'a, K>,
    indicators: &SessionIndicatorsViewModel,
    context_percent: Option<u8>,
    width: usize,
) -> (&'d [DockedSegment<'a, K>], SpinePlan) {
    // A form fits a row that keeps at least two columns beside it for the
    // spine, the room the slot has always needed.
    let fits = |form: &[DockedSegment<'a, K>]| dock_width(form) + 2 <= width;
    let widest = SpinePlan::new(indicators, HealthDetail::Full, true, context_percent);
    let shortened = dock
        .forms
        .iter()
        .find(|form| fits(form) && widest.width() <= width - dock_width(form));
    if let Some(form) = shortened {
        return (form, widest);
    }
    dock.forms
        .last()
        .into_iter()
        .chain(&dock.fallbacks)
        .find(|form| fits(form))
        .map_or_else(
            || (&[][..], SpinePlan::fit(indicators, context_percent, width)),
            |form| {
                let spine = width - dock_width(form);
                (
                    form.as_slice(),
                    SpinePlan::fit(indicators, context_percent, spine),
                )
            },
        )
}

/// Draw the live recorder's relay notice (`specs/ah-agent-record.md` § "Relay
/// guarantees"), `⚠ <notice>`, at the left edge of the footer row `area` in
/// the warning color, and return the rest of the row for the footer spine.
/// The notice has priority over the health group: on a row too narrow for
/// both it keeps the whole row (clipped at its end).
pub fn render_relay_notice(frame: &mut Frame<'_>, area: Rect, notice: &str, theme: &Theme) -> Rect {
    let margin = FOOTER_MARGIN_X as usize;
    let text = format!("{}\u{26a0} {notice} ", " ".repeat(margin));
    let width = u16::try_from(text.width()).unwrap_or(u16::MAX).min(area.width);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(theme.warning).add_modifier(ratatui::style::Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.bg)),
        Rect { width, ..area },
    );
    Rect {
        x: area.x + width,
        width: area.width - width,
        ..area
    }
}

/// Render the unified footer spine into `area`.
///
/// Draws the left health group and the right `Context: N%` + affordance slot,
/// reserving the slot's width up-front so the health/context text never overlaps
/// it. A conditional scroll indicator (from `indicators.scroll`) is docked just
/// left of `Context: N%`.
///
/// When the row is too narrow for every segment it degrades by whole segments
/// (see [`SpinePlan::fit`]) instead of clipping a label mid-word; the slot and
/// `Context: N%` keep their right-docked place for as long as they fit.
///
/// Returns the slot [`Rect`] **only when it is clickable** (the interactive
/// switch affordance), so the caller can register its view-specific `SwitchUi`
/// hit zone. The passive ACP label is drawn but returns `None` (no hit zone),
/// exactly as before.
pub fn render_unified_status_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: &Theme,
    indicators: &SessionIndicatorsViewModel,
    context_percent: Option<u8>,
    slot_label: &str,
    slot_clickable: bool,
) -> Option<Rect> {
    let slot = DockedSegment::affordance_slot(slot_label, theme, slot_clickable.then_some(()));
    let dock = RightDock {
        forms: vec![slot.into_iter().collect()],
        fallbacks: Vec::new(),
    };
    render_docked_status_bar(frame, area, theme, indicators, context_percent, &dock)
        .into_iter()
        .next()
        .map(|((), rect)| rect)
}

/// Render the unified footer spine into `area` with a right dock of one or
/// more segments that may shorten (see [`RightDock`]): the general form of
/// [`render_unified_status_bar`], whose dock is the affordance slot alone. The
/// live recorder's native view docks its switch affordance, inbox segment and
/// leader caption this way (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ5).
///
/// Every label is drawn whole or not at all. Returns the hit zone and drawn
/// rect of each segment shown that carries one, left to right.
pub fn render_docked_status_bar<K: Clone>(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: &Theme,
    indicators: &SessionIndicatorsViewModel,
    context_percent: Option<u8>,
    dock: &RightDock<'_, K>,
) -> Vec<(K, Rect)> {
    let margin = FOOTER_MARGIN_X;
    let (segments, plan) = plan_row(dock, indicators, context_percent, area.width as usize);

    // The dock is carved off the far-right edge; `plan_row` only picks a
    // form that leaves the spine room beside it.
    let dock_columns = u16::try_from(dock_width(segments)).unwrap_or(area.width);
    let footer_area = Rect {
        width: area.width.saturating_sub(dock_columns),
        ..area
    };
    let inner = footer_area.width as usize;

    // Left health group: ⛨ halts • ◳ changes · disk (full or compact labels).
    let mut left: Vec<Span> = vec![Span::raw(" ".repeat(margin as usize))];
    left.extend(plan.health.into_spans(indicators, theme));
    let left_width = Line::from(left.clone()).width();

    // Right group: optional scroll indicator, then Context: N%.
    let mut right: Vec<Span> = Vec::new();
    if let Some(scroll) = plan.scroll {
        right.push(Span::styled(scroll, Style::default().fg(theme.muted)));
        right.push(Span::raw(SCROLL_GAP));
    }
    if let Some((label, pct)) = plan.context {
        right.push(Span::styled(
            label,
            Style::default().fg(context_color(pct, theme)),
        ));
    }
    let right_width = Line::from(right.clone()).width();

    // Flexible spacer right-aligns the right group, leaving a trailing gutter.
    // `SpinePlan::fit` guarantees the segments fit, so nothing is clipped.
    let content = left_width + right_width + margin as usize;
    let spacer = inner.saturating_sub(content);

    let mut spans = left;
    spans.push(Span::raw(" ".repeat(spacer)));
    spans.extend(right);
    spans.push(Span::raw(" ".repeat(margin as usize)));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        footer_area,
    );

    // The dock, left to right, each segment followed by its gap. The
    // interactive switch affordance uses the accent color; the passive ACP
    // label is muted so it reads as informational (`affordance_slot`).
    let mut hits = Vec::new();
    let mut x = footer_area.x + footer_area.width;
    for segment in segments {
        let text_width = u16::try_from(segment.text.width()).unwrap_or(u16::MAX);
        let drawn = Rect {
            x,
            y: area.y,
            width: text_width.saturating_add(segment.gap),
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(segment.text, segment.style),
                Span::raw(" ".repeat(segment.gap as usize)),
            ]))
            .style(Style::default().bg(theme.bg)),
            drawn,
        );
        if let Some(hit) = &segment.hit {
            hits.push((
                hit.clone(),
                Rect {
                    width: text_width,
                    ..drawn
                },
            ));
        }
        x = x.saturating_add(drawn.width);
    }
    hits
}

#[cfg(test)]
mod tests {
    //! Render tests of the footer spine's narrow-width degradation
    //! (`specs/Agent-Activity-TUI-PRD.md` § Footer, "When the row is too
    //! narrow"). Each test draws the bar alone into a one-row `TestBackend`.

    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const MIB: u64 = 1024 * 1024;
    /// A passive (non-clickable) slot label, drawn like the ACP session's
    /// label: the close-session hint the live recorder docked here before its
    /// leader caption replaced it (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ5).
    const CLOSE_HINT: &str = " F10 Close session ";

    /// 3 halts, 5 changes / 412 MB, scrolled to 42/61 (scroll indicator shown).
    fn scrolled_indicators() -> SessionIndicatorsViewModel {
        SessionIndicatorsViewModel::derive(3, 5, 412 * MIB, 42, 61, 24)
    }

    /// Render the bar at `width` and return the row as display cells
    /// (one `String` per buffer cell, so wide glyphs keep their column).
    fn render_cells(
        width: u16,
        indicators: &SessionIndicatorsViewModel,
        context: Option<u8>,
        slot: &str,
    ) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("terminal");
        terminal
            .draw(|f| {
                let area = f.area();
                render_unified_status_bar(
                    f,
                    area,
                    &Theme::default(),
                    indicators,
                    context,
                    slot,
                    false,
                );
            })
            .expect("render");
        let buffer = terminal.backend().buffer();
        (0..width).map(|x| buffer[(x, 0)].symbol().to_string()).collect()
    }

    fn row(cells: &[String]) -> String {
        cells.concat()
    }

    /// The row with runs of spaces collapsed, for order-of-segments checks.
    fn words(cells: &[String]) -> String {
        row(cells).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Display column at which `needle` starts in the row, if present.
    fn col_of(cells: &[String], needle: &str) -> Option<usize> {
        let text = row(cells);
        text.find(needle).map(|byte| text[..byte].width())
    }

    /// Every word the bar may legitimately show. A word that is not in this
    /// set is a label cut mid-way (e.g. `recor`, `Cont`, `halt`).
    fn vocabulary() -> Vec<String> {
        let vm = scrolled_indicators();
        let full = format!(
            "{} {} {} Context: 45% {CLOSE_HINT}",
            vm.halts_label(),
            vm.changes_label(),
            vm.scroll.expect("scrolled").label()
        );
        let mut vocab: Vec<String> = full.split_whitespace().map(str::to_string).collect();
        vocab.push("\u{2022}".to_string());
        vocab
    }

    fn assert_no_cut_words(width: u16, cells: &[String]) {
        let vocab = vocabulary();
        for word in row(cells).split_whitespace() {
            assert!(
                vocab.iter().any(|v| v == word),
                "width {width}: word {word:?} is not a whole footer word (label cut mid-way?); \
                 row: {:?}",
                words(cells)
            );
        }
    }

    #[test]
    fn status_bar_never_cuts_a_word_at_any_width() {
        let vm = scrolled_indicators();
        for width in 1..=130u16 {
            let cells = render_cells(width, &vm, Some(45), CLOSE_HINT);
            assert_no_cut_words(width, &cells);
            let cells = render_cells(width, &vm, None, "");
            assert_no_cut_words(width, &cells);
        }
    }

    /// The degradation order, widest to narrowest: full + scroll, then the
    /// scroll indicator dropped, then compact labels, then the disk size
    /// dropped, then the changes and halts segments, while `Context: N%` and
    /// the slot stay.
    #[test]
    fn status_bar_degrades_by_whole_segments_in_order() {
        let vm = scrolled_indicators();
        let cases: &[(u16, &str)] = &[
            (
                120,
                "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} 412 MB \
                 42/61 \u{2195} Context: 45% F10 Close session",
            ),
            (
                90,
                "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} 412 MB \
                 Context: 45% F10 Close session",
            ),
            (
                60,
                "\u{26E8} 3 \u{2022} \u{25F3} 5 \u{00B7} 412 MB Context: 45% F10 Close session",
            ),
            (
                48,
                "\u{26E8} 3 \u{2022} \u{25F3} 5 Context: 45% F10 Close session",
            ),
            (40, "\u{26E8} 3 Context: 45% F10 Close session"),
            (36, "Context: 45% F10 Close session"),
            (30, "F10 Close session"),
            (22, "F10 Close session"),
            // Too narrow for the slot: it is omitted and its room goes back
            // to the spine, which shows what fits there.
            (20, "\u{26E8} 3 Context: 45%"),
            (16, "Context: 45%"),
            (12, ""),
        ];
        for &(width, expected) in cases {
            let cells = render_cells(width, &vm, Some(45), CLOSE_HINT);
            assert_eq!(words(&cells), expected, "width {width}");
        }
    }

    /// `Context: N%` and the slot hint stay docked at the same distance from
    /// the right edge at every width that has room for them.
    #[test]
    fn status_bar_keeps_context_and_slot_in_place() {
        let vm = scrolled_indicators();
        let slot_w = CLOSE_HINT.width();
        let context_w = "Context: 45%".width();
        for width in [120u16, 90, 80, 60, 48, 40, 36] {
            let cells = render_cells(width, &vm, Some(45), CLOSE_HINT);
            let w = width as usize;
            assert_eq!(
                col_of(&cells, CLOSE_HINT.trim()),
                Some(w - FOOTER_MARGIN_X as usize - slot_w + 1),
                "width {width}: slot hint is right-docked; row {:?}",
                words(&cells)
            );
            assert_eq!(
                col_of(&cells, "Context: 45%"),
                Some(w - FOOTER_MARGIN_X as usize - slot_w - FOOTER_MARGIN_X as usize - context_w),
                "width {width}: Context keeps its place; row {:?}",
                words(&cells)
            );
        }
    }

    /// Without a slot and a context figure the health group alone degrades
    /// the same way, and a row too narrow for anything is left blank.
    #[test]
    fn status_bar_health_group_alone_degrades_then_blanks() {
        let vm = scrolled_indicators();
        let cases: &[(u16, &str)] = &[
            (
                80,
                "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} 412 MB \
                 42/61 \u{2195}",
            ),
            (
                60,
                "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} 412 MB",
            ),
            (30, "\u{26E8} 3 \u{2022} \u{25F3} 5 \u{00B7} 412 MB"),
            (12, "\u{26E8} 3 \u{2022} \u{25F3} 5"),
            (6, "\u{26E8} 3"),
            (3, ""),
        ];
        for &(width, expected) in cases {
            let cells = render_cells(width, &vm, None, "");
            assert_eq!(words(&cells), expected, "width {width}");
        }
    }

    /// `fitted_health_spans` (used by footer overlays such as the
    /// exit-confirmation prompt) never exceeds its budget and gives up whole
    /// segments in the same order as the bar.
    #[test]
    fn fitted_health_spans_fit_their_budget_by_whole_segments() {
        let vm = scrolled_indicators();
        let theme = Theme::default();
        let text = |budget: usize| -> String {
            let line = Line::from(fitted_health_spans(&vm, &theme, budget));
            assert!(
                line.width() <= budget,
                "budget {budget}: {} columns",
                line.width()
            );
            line.spans.iter().map(|s| s.content.as_ref()).collect()
        };
        for budget in 0..=80 {
            text(budget);
        }
        let cases: &[(usize, &str)] = &[
            (
                80,
                "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} 412 MB",
            ),
            (40, "\u{26E8} 3 \u{2022} \u{25F3} 5 \u{00B7} 412 MB"),
            (12, "\u{26E8} 3 \u{2022} \u{25F3} 5"),
            (5, "\u{26E8} 3"),
            (2, ""),
        ];
        for &(budget, expected) in cases {
            assert_eq!(text(budget), expected, "budget {budget}");
        }
    }

    // -----------------------------------------------------------------------
    // The right dock with forms that shorten (the live recorder's switch
    // affordance, inbox segment and leader caption, `specs/ah-agent-record.md`
    // §6.0.5 LRK-AREQ5) planned together with the spine.
    // -----------------------------------------------------------------------

    const AFFORDANCE: &str = " Switch to AH TUI ";
    const AFFORDANCE_SHORT: &str = " AH TUI ";
    const CAPTION: &str = "Ctrl+^ to execute AH commands";
    const CAPTION_SHORT: &str = "Ctrl+^ AH commands";
    const INBOX_COUNT: &str = " 3 ";

    fn segment(
        text: &'static str,
        gap: u16,
        hit: Option<&'static str>,
    ) -> DockedSegment<'static, &'static str> {
        DockedSegment {
            text,
            style: Style::default(),
            gap,
            hit,
        }
    }

    /// The live recorder's dock, built the way `session_viewer.rs`
    /// (`live_status_dock`) builds it, with or without the inbox segment.
    fn live_dock(with_inbox: bool) -> RightDock<'static, &'static str> {
        let form = |slot: Option<&'static str>, inbox: bool, caption: &'static str| {
            let mut segments = Vec::new();
            if let Some(slot) = slot {
                segments.push(segment(slot, FOOTER_MARGIN_X, Some("switch")));
            }
            if inbox && with_inbox {
                segments.push(segment("\u{2039}", 0, Some("prev")));
                segments.push(segment(INBOX_COUNT, 0, None));
                segments.push(segment("\u{203a}", 2, Some("next")));
            }
            segments.push(segment(caption, FOOTER_MARGIN_X, Some("leader")));
            segments
        };
        RightDock {
            forms: vec![
                form(Some(AFFORDANCE), true, CAPTION),
                form(Some(AFFORDANCE), true, CAPTION_SHORT),
                form(Some(AFFORDANCE_SHORT), true, CAPTION_SHORT),
            ],
            fallbacks: vec![
                form(None, true, CAPTION_SHORT),
                form(None, false, CAPTION_SHORT),
            ],
        }
    }

    /// Render the bar with `dock` at `width`; the row as display cells and
    /// the hit zones returned.
    fn render_dock_cells(
        width: u16,
        indicators: &SessionIndicatorsViewModel,
        context: Option<u8>,
        dock: &RightDock<'static, &'static str>,
    ) -> (Vec<String>, Vec<(&'static str, Rect)>) {
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("terminal");
        let mut hits = Vec::new();
        terminal
            .draw(|f| {
                let area = f.area();
                hits =
                    render_docked_status_bar(f, area, &Theme::default(), indicators, context, dock);
            })
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells = (0..width).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        (cells, hits)
    }

    /// The text the cells of `rect` show.
    fn text_at(cells: &[String], rect: Rect) -> String {
        cells[rect.x as usize..(rect.x + rect.width) as usize].concat()
    }

    fn dock_vocabulary() -> Vec<String> {
        let mut vocab = vocabulary();
        for text in [
            AFFORDANCE,
            AFFORDANCE_SHORT,
            CAPTION,
            CAPTION_SHORT,
            INBOX_COUNT,
        ] {
            vocab.extend(text.split_whitespace().map(str::to_string));
        }
        vocab.extend(["\u{2039}".to_string(), "\u{203a}".to_string()]);
        vocab
    }

    /// At every width from 1 to 130 columns, with and without the inbox
    /// segment: no word is cut, the caption (when shown) ends the row at the
    /// right gutter, every hit zone covers exactly its segment's text, and
    /// the indicators stay whole (scroll position included) until both the
    /// caption and the affordance are in their short forms.
    #[test]
    fn docked_status_bar_shortens_the_dock_before_any_indicator_drops() {
        let vm = scrolled_indicators();
        let vocab = dock_vocabulary();
        let full_spine = [
            vm.halts_label(),
            vm.changes_label(),
            vm.scroll.expect("scrolled").label(),
            "Context: 45%".to_string(),
        ];
        for with_inbox in [false, true] {
            let dock = live_dock(with_inbox);
            for width in 1..=130u16 {
                let (cells, hits) = render_dock_cells(width, &vm, Some(45), &dock);
                let text = row(&cells);
                for word in text.split_whitespace() {
                    assert!(
                        vocab.iter().any(|v| v == word),
                        "width {width}, inbox {with_inbox}: word {word:?} cut: {:?}",
                        words(&cells)
                    );
                }
                for (hit, rect) in &hits {
                    let expected: &[&str] = match *hit {
                        "switch" => &[AFFORDANCE, AFFORDANCE_SHORT],
                        "leader" => &[CAPTION, CAPTION_SHORT],
                        "prev" => &["\u{2039}"],
                        "next" => &["\u{203a}"],
                        other => panic!("unexpected hit zone {other}"),
                    };
                    assert!(
                        expected.contains(&text_at(&cells, *rect).as_str()),
                        "width {width}: hit zone {hit} covers {:?}",
                        text_at(&cells, *rect)
                    );
                }
                let trimmed = text.trim_end();
                if hits.iter().any(|(hit, _)| *hit == "leader") {
                    assert_eq!(
                        trimmed.width() + FOOTER_MARGIN_X as usize,
                        width as usize,
                        "width {width}: the caption is right-docked: {trimmed:?}"
                    );
                }
                let shows_full_spine = full_spine.iter().all(|label| text.contains(label.as_str()));
                let short_forms =
                    trimmed.ends_with(CAPTION_SHORT) && !text.contains(AFFORDANCE.trim());
                assert!(
                    shows_full_spine
                        || short_forms
                        || !trimmed.ends_with(CAPTION_SHORT) && !trimmed.ends_with(CAPTION),
                    "width {width}, inbox {with_inbox}: an indicator dropped before both \
                     short forms: {:?}",
                    words(&cells)
                );
                assert_eq!(
                    with_inbox && text.contains(INBOX_COUNT.trim()) && text.contains('\u{2039}'),
                    hits.iter().any(|(hit, _)| *hit == "prev"),
                    "width {width}: the inbox buttons are hit zones when shown"
                );
            }
        }
    }

    /// Without the inbox segment, widest to narrowest: the full forms with
    /// every indicator; the short caption; the short affordance too; then the
    /// indicators degrade in the PRD's order beside the short forms; a row too
    /// narrow for them gives up the affordance, and then the caption.
    #[test]
    fn docked_status_bar_degrades_in_the_specified_order() {
        let vm = scrolled_indicators();
        let dock = live_dock(false);
        let spine = "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} \
                     412 MB 42/61 \u{2195} Context: 45%";
        let cases: &[(u16, String)] = &[
            (
                130,
                format!("{spine} Switch to AH TUI Ctrl+^ to execute AH commands"),
            ),
            (118, format!("{spine} Switch to AH TUI Ctrl+^ AH commands")),
            (106, format!("{spine} AH TUI Ctrl+^ AH commands")),
            (
                100,
                "\u{26E8} 3 halts prevented \u{2022} \u{25F3} 5 changes recorded \u{00B7} \
                 412 MB Context: 45% AH TUI Ctrl+^ AH commands"
                    .to_string(),
            ),
            (
                60,
                "\u{26E8} 3 \u{2022} \u{25F3} 5 Context: 45% AH TUI Ctrl+^ AH commands".to_string(),
            ),
            (30, "AH TUI Ctrl+^ AH commands".to_string()),
            (29, "Ctrl+^ AH commands".to_string()),
            (21, "Ctrl+^ AH commands".to_string()),
            // Too narrow for the caption: the spine takes the whole row.
            (20, "\u{26E8} 3 Context: 45%".to_string()),
        ];
        for (width, expected) in cases {
            let (cells, _) = render_dock_cells(*width, &vm, Some(45), &dock);
            assert_eq!(&words(&cells), expected, "width {width}");
        }
    }

    /// The single-slot dock of [`render_unified_status_bar`] is the same
    /// planner: a clickable affordance returns its drawn rect, a passive one
    /// none.
    #[test]
    fn unified_status_bar_returns_the_rect_of_a_clickable_slot_only() {
        let vm = scrolled_indicators();
        let mut terminal = Terminal::new(TestBackend::new(120, 1)).expect("terminal");
        let mut clickable = None;
        let mut passive = Some(Rect::default());
        terminal
            .draw(|f| {
                let area = f.area();
                let theme = Theme::default();
                clickable =
                    render_unified_status_bar(f, area, &theme, &vm, Some(45), AFFORDANCE, true);
                passive =
                    render_unified_status_bar(f, area, &theme, &vm, Some(45), AFFORDANCE, false);
            })
            .expect("render");
        let cells: Vec<String> = {
            let buffer = terminal.backend().buffer();
            (0..120).map(|x| buffer[(x, 0)].symbol().to_string()).collect()
        };
        let rect = clickable.expect("the clickable slot's rect");
        assert_eq!(text_at(&cells, rect), AFFORDANCE);
        assert_eq!(rect.x + rect.width + FOOTER_MARGIN_X, 120);
        assert_eq!(passive, None);
    }

    /// The live recorder's relay notice takes the left edge and leaves the
    /// rest of the row to the spine, which still shows `Context: N%`.
    #[test]
    fn the_relay_notice_takes_the_left_edge_and_keeps_the_spine() {
        let vm = scrolled_indicators();
        let mut terminal = Terminal::new(TestBackend::new(120, 1)).expect("terminal");
        terminal
            .draw(|f| {
                let area = f.area();
                let theme = Theme::default();
                let rest = render_relay_notice(f, area, "terminal not draining", &theme);
                assert!(rest.x > area.x && rest.right() == area.right(), "{rest:?}");
                render_unified_status_bar(f, rest, &theme, &vm, Some(45), "", false);
            })
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> = (0..120).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        let text = words(&cells);
        assert!(
            text.starts_with("\u{26a0} terminal not draining "),
            "{text}"
        );
        assert!(text.ends_with("Context: 45%"), "{text}");
    }
}
