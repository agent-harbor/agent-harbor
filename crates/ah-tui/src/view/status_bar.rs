// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's status row, one renderer for every view: the native
//! live recorder and post-record viewer (`view/session_viewer.rs`) and the
//! Agent Activity view (`view/agent_session_view.rs`), so the row stays put
//! across a runtime UI switch (`specs/Session-Viewer-Status-Bar.md`).
//!
//! A view describes its row as a [`StatusRow`]: its widgets in template order
//! with the point where the right-aligned group starts (the template's
//! `{spacer}`, § Layout), and the gutter its agent uses ([`resolve_status_row_gutter`],
//! § Gutters). [`render_status_row`] lays it out at the row's width, giving
//! up whole widgets in the order of § "When the row is too narrow"
//! ([`narrowing_steps`], [`GIVE_UP_ORDER`]), so no label is ever cut
//! mid-word. Native live recorder of a Claude Code session, its indicators
//! in the WebUI instructions card's order (spend · context · halts prevented ·
//! changes recorded; the TUI shows no model):
//!
//! ```text
//!   $3.12 • 34% ctx • 0 halts prevented • 5 changes recorded · 412 MB      Ctrl+6 to execute AH commands
//! ```
//!
//! View-specific overlays that replace the row (the native exit-confirmation
//! prompt, the Activity search footer, the fork tooltip, the live recorder's
//! leader-mode row) are handled by the callers; the relay notice takes the
//! row's left edge ([`render_relay_notice`]) before the row is laid out in
//! the rest.
//!
//! The vi-style `EDITING`/`SEARCH`/`NORMAL` mode text, the inline shortcut
//! chips and the scroll position are not in the row (§ Not in the row).

use ah_domain_types::AgentSoftware;
pub use ah_recorder::screen_gutter::{Gutter, MAX_GUTTER};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view_model::context_breakdown::CostSegment;
use crate::view_model::session_indicators::SessionIndicatorsViewModel;

/// The gutter of a session whose agent is not in [`STATUS_ROW_INSETS`], and
/// of the Agent Activity view and structured sessions
/// (`specs/Session-Viewer-Status-Bar.md` § Gutters).
pub const DEFAULT_STATUS_ROW_INSET: u16 = 1;

/// The gutter table (`specs/Session-Viewer-Status-Bar.md` § Gutters,
/// SVSB-AREQ5): the blank columns each third-party agent keeps at the edges of
/// its own rows. The native views' status row uses it at both ends until a
/// gutter has been measured from the agent's own screen
/// ([`resolve_status_row_gutter`]). Claude Code starts its rows (its
/// `⏵⏵ bypass permissions` line, its prompt box) at the third column.
pub const STATUS_ROW_INSETS: &[(AgentSoftware, u16)] = &[(AgentSoftware::Claude, 2)];

/// `tui.status-bar.gutter` (`specs/Session-Viewer-Status-Bar.md`
/// § Configuration): the native views' gutter measured from the agent's
/// screen, or set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GutterSetting {
    /// `"auto"` (the default): measured (SVSB-AREQ5).
    #[default]
    Auto,
    /// `<n>` or `[<left>, <right>]`, each 0 to [`MAX_GUTTER`].
    Fixed(Gutter),
}

/// The native views' status-row gutter (SVSB-AREQ5, § Gutters): the
/// configured one when `setting` sets one; otherwise the gutter `measured`
/// from the agent's screen ([`ah_recorder::TerminalState::measured_gutter`]),
/// or, until one has been, the gutter table's `fallback_inset` at both ends.
pub fn resolve_status_row_gutter(
    setting: GutterSetting,
    measured: Option<Gutter>,
    fallback_inset: u16,
) -> Gutter {
    match setting {
        GutterSetting::Fixed(gutter) => gutter,
        GutterSetting::Auto => measured.unwrap_or(Gutter::both(fallback_inset)),
    }
}

/// The gutter table's inset for a native view of a session of `agent`
/// ([`STATUS_ROW_INSETS`]); [`DEFAULT_STATUS_ROW_INSET`] for an agent not in
/// it or an unknown one. The fallback of [`resolve_status_row_gutter`].
pub fn status_row_inset(agent: Option<AgentSoftware>) -> u16 {
    agent
        .and_then(|agent| {
            STATUS_ROW_INSETS
                .iter()
                .find(|(software, _)| *software == agent)
                .map(|&(_, inset)| inset)
        })
        .unwrap_or(DEFAULT_STATUS_ROW_INSET)
}

/// Threshold-based color for the `N% ctx` figure, shared with the context
/// breakdown's occupancy row:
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

/// Separator between adjacent widgets of a group.
const WIDGET_SEPARATOR: &str = " \u{2022} ";
/// Separator before and between docked widgets (`switch`, `acp`, `leader`).
const DOCKED_SEPARATOR: &str = "  ";
/// The narrowest the spacer between the left and the right group gets, so
/// the two groups never read as one.
const MIN_SPACER: usize = 2;

/// The kinds of widget the row lays out (`specs/Session-Viewer-Status-Bar.md`
/// § Configuration, the widget table): every built-in widget, and the
/// widgets Extensions contribute (SVSB-AREQ9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetKind {
    /// `‹ N ›` (LRK-AREQ7).
    Inbox,
    /// `N halts prevented`.
    Halts,
    /// `N changes recorded · S MB` (SVSB-AREQ1).
    Changes,
    /// `$12.34` / `~$12.34` (SVSB-AREQ6).
    Cost,
    /// `$4.20/h` / `~$4.20/h` (SVSB-AREQ10).
    CostRate,
    /// `⟳ 1h40m` / `⟳ resets 2h` (SVSB-AREQ7), while the hub serves the
    /// session's account a runway or a reset; a view with no hub source
    /// supplies none, and the widget takes no space.
    Runway,
    /// `shared · N`. A template may name it; no view supplies the widget
    /// yet, so it takes no space.
    Shared,
    /// `N% ctx` (SVSB-AREQ3).
    Context,
    /// `<key> Switch to <destination> TUI` (SVSB-AREQ4).
    Switch,
    /// `<agent> (ACP)`, or the read-only banner of a joined shared session.
    Acp,
    /// `<leader> to execute AH commands` (LRK-AREQ5).
    Leader,
    /// A widget an Extension contributes, `<plugin-id>.<widget-id>`
    /// (SVSB-AREQ9); its name is the widget's [`StatusWidget::name`].
    Contributed,
}

impl WidgetKind {
    /// The built-in widget a template names `name`; `None` for `spacer`, a
    /// contributed name and an unknown one.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "inbox" => Self::Inbox,
            "halts" => Self::Halts,
            "changes" => Self::Changes,
            "cost" => Self::Cost,
            "cost-rate" => Self::CostRate,
            "runway" => Self::Runway,
            "shared" => Self::Shared,
            "context" => Self::Context,
            "switch" => Self::Switch,
            "acp" => Self::Acp,
            "leader" => Self::Leader,
            _ => return None,
        })
    }

    /// Docked widgets are set off from their neighbours by two spaces instead
    /// of `•` (§ Layout).
    fn is_docked(self) -> bool {
        matches!(self, Self::Switch | Self::Acp | Self::Leader)
    }
}

/// The three views, each with its own default template (§ Layout) and its
/// own template key (§ Configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusView {
    /// The native live recorder.
    NativeLive,
    /// The native post-record viewer, and the `.ahr` replay viewer.
    PostRecord,
    /// The Agent Activity view.
    Activity,
}

impl StatusView {
    /// The view's default template (§ Layout). The indicators are in the
    /// WebUI instructions card's order: spend (the cost, its rate and the
    /// runway), context, halts prevented, changes recorded.
    pub fn default_template_text(self) -> &'static str {
        match self {
            Self::NativeLive => {
                "{inbox} {cost} {cost-rate} {runway} {context} {halts} {changes} {shared} {spacer} \
                 {leader}"
            }
            // The `.ahr` replay viewer is laid out from this template too: it
            // supplies the leader caption where the post-record viewer
            // supplies the switch, and neither shows the other's widget.
            Self::PostRecord => {
                "{cost} {cost-rate} {context} {halts} {changes} {shared} {spacer} {switch} \
                 {leader}"
            }
            Self::Activity => {
                "{inbox} {cost} {cost-rate} {runway} {context} {halts} {changes} {shared} {spacer} \
                 {switch} {acp}"
            }
        }
    }

    /// The view's own template key under `[tui.status-bar]`, which wins over
    /// `template`.
    pub fn template_key(self) -> &'static str {
        match self {
            Self::NativeLive => "template-native-live",
            Self::PostRecord => "template-post-record",
            Self::Activity => "template-activity",
        }
    }
}

pub use ah_config_types::status_bar_template::{TemplateEntry, TemplateError};

/// A parsed template (SVSB-AREQ8): the widgets in order, each once, with at
/// most one `{spacer}` (`ah_config_types::status_bar_template`, the one
/// grammar the configuration loader checks too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusTemplate {
    entries: Vec<TemplateEntry>,
}

impl StatusTemplate {
    /// Parse a template's text.
    pub fn parse(text: &str) -> Result<Self, TemplateError> {
        ah_config_types::status_bar_template::parse_template(text).map(|entries| Self { entries })
    }

    /// The default template of `view` (§ Layout).
    pub fn default_for(view: StatusView) -> Self {
        Self::parse(view.default_template_text()).expect("the default templates parse")
    }

    /// The entries in order.
    pub fn entries(&self) -> &[TemplateEntry] {
        &self.entries
    }

    /// The contributed widgets the template names.
    pub fn contributed_names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().filter_map(|entry| match entry {
            TemplateEntry::Contributed(name) => Some(name.as_str()),
            _ => None,
        })
    }
}

/// The status row's configured layout (`specs/Session-Viewer-Status-Bar.md`
/// § Configuration): `tui.status-bar.template`, the per-view templates that
/// win over it, and `tui.status-bar.drop-order`, as read from the user file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusBarLayout {
    pub template: Option<String>,
    pub template_native_live: Option<String>,
    pub template_post_record: Option<String>,
    pub template_activity: Option<String>,
    pub drop_order: Option<Vec<String>>,
}

impl StatusBarLayout {
    /// The template configured for `view` with its key: the per-view key
    /// when set, else `template`; `None` when neither is.
    fn configured(&self, view: StatusView) -> Option<(&'static str, &str)> {
        let per_view = match view {
            StatusView::NativeLive => &self.template_native_live,
            StatusView::PostRecord => &self.template_post_record,
            StatusView::Activity => &self.template_activity,
        };
        per_view
            .as_deref()
            .map(|text| (view.template_key(), text))
            .or_else(|| self.template.as_deref().map(|text| ("template", text)))
    }

    /// The drop order's entries, `None` when it is not configured. An entry
    /// that names no widget is left out (`ah config` reports it, with its
    /// file); a contributed widget that is not in the row drops nothing.
    pub fn drop_order(&self) -> Option<Vec<TemplateEntry>> {
        self.drop_order.as_ref().map(|names| {
            names
                .iter()
                .filter_map(|name| {
                    ah_config_types::status_bar_template::parse_drop_order_name(name).ok()
                })
                .collect()
        })
    }
}

/// How long the viewer says, in the relay notice's place, that a template
/// was rejected (SVSB-AREQ8: "says once").
pub const TEMPLATE_NOTICE_DURATION: std::time::Duration = std::time::Duration::from_secs(10);

/// A view's template as configured, resolved against the widgets its
/// plugins contribute, and the one-time notice of a rejected template
/// (SVSB-AREQ8, § Configuration).
#[derive(Debug, Default)]
pub struct StatusTemplateState {
    layout: StatusBarLayout,
    /// The rejection last announced and when it was first shown: the same
    /// rejection is announced once, a different one again.
    announced: std::cell::RefCell<Option<(String, std::time::Instant)>>,
}

impl Clone for StatusTemplateState {
    fn clone(&self) -> Self {
        Self {
            layout: self.layout.clone(),
            announced: std::cell::RefCell::new(self.announced.borrow().clone()),
        }
    }
}

impl StatusTemplateState {
    /// The state of a configured `layout`.
    pub fn new(layout: StatusBarLayout) -> Self {
        Self {
            layout,
            announced: Default::default(),
        }
    }

    /// The configured layout.
    pub fn layout(&self) -> &StatusBarLayout {
        &self.layout
    }

    /// The template `view` lays its row out from at `now`, and the notice to
    /// show in the relay notice's place, if any.
    ///
    /// The configured template is rejected when it does not parse (an
    /// unknown name, a second `{spacer}`, text outside braces) or names a
    /// contributed widget no enabled plugin declares (`contributed`); a name
    /// whose plugin host has not said what it runs yet is not a rejection.
    /// A rejected template gives the view's default, and the notice naming
    /// the key and the reason for [`TEMPLATE_NOTICE_DURATION`] from the
    /// first time this rejection is resolved.
    pub fn resolve(
        &self,
        view: StatusView,
        contributed: &crate::view_model::contributed_widgets::ContributedWidgets,
        now: std::time::Instant,
    ) -> (StatusTemplate, Option<String>) {
        use crate::view_model::contributed_widgets::Known;
        let Some((key, text)) = self.layout.configured(view) else {
            return (StatusTemplate::default_for(view), None);
        };
        let rejection = match StatusTemplate::parse(text) {
            Err(error) => Some(error.to_string()),
            Ok(template) => {
                let unknown = template
                    .contributed_names()
                    .find(|name| contributed.knows(name) == Known::No)
                    .map(|name| TemplateError::UnknownWidget(name.to_string()).to_string());
                match unknown {
                    None => return (template, None),
                    Some(reason) => Some(reason),
                }
            }
        };
        let notice = rejection.map(|reason| format!("tui.status-bar.{key} rejected: {reason}"));
        let mut announced = self.announced.borrow_mut();
        if let Some(notice) = &notice {
            if announced.as_ref().is_none_or(|(text, _)| text != notice) {
                *announced = Some((notice.clone(), now));
            }
        }
        let shown = announced
            .as_ref()
            .filter(|(text, at)| {
                Some(text) == notice.as_ref()
                    && now.saturating_duration_since(*at) < TEMPLATE_NOTICE_DURATION
            })
            .map(|(text, _)| text.clone());
        (StatusTemplate::default_for(view), shown)
    }
}

/// One run of a widget's text, in one style, with the hit zone the caller
/// registers for exactly the cells it is drawn in (`None`: passive).
#[derive(Debug, Clone)]
pub struct Piece<K> {
    pub text: String,
    pub style: Style,
    pub hit: Option<K>,
}

impl<K> Piece<K> {
    fn new(text: impl Into<String>, style: Style, hit: Option<K>) -> Self {
        Self {
            text: text.into(),
            style,
            hit,
        }
    }
}

/// A widget of the row: its forms, widest first, each the pieces it is drawn
/// as left to right.
#[derive(Debug, Clone)]
pub struct StatusWidget<K> {
    kind: WidgetKind,
    /// A contributed widget's `<plugin-id>.<widget-id>`; `None` for a
    /// built-in one.
    name: Option<String>,
    forms: Vec<Vec<Piece<K>>>,
}

impl<K> StatusWidget<K> {
    fn built_in(kind: WidgetKind, forms: Vec<Vec<Piece<K>>>) -> Self {
        Self {
            kind,
            name: None,
            forms,
        }
    }

    /// The widget's kind.
    pub fn kind(&self) -> WidgetKind {
        self.kind
    }

    /// A contributed widget's name, `<plugin-id>.<widget-id>`.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Whether this is the widget the template entry `entry` names.
    fn is(&self, entry: &TemplateEntry) -> bool {
        match entry {
            TemplateEntry::BuiltIn(name) => WidgetKind::from_name(name) == Some(self.kind),
            TemplateEntry::Contributed(name) => self.name.as_deref() == Some(name.as_str()),
            TemplateEntry::Spacer => false,
        }
    }

    /// A widget an Extension contributes (SVSB-AREQ9): `name` is its
    /// `<plugin-id>.<widget-id>`, `forms` its texts widest first, each with
    /// its style, all in the hit zone `hit` (`None`: no action). The row picks
    /// the widest form that fits and never shows other text. `None` when it
    /// has no non-empty form.
    pub fn contributed(name: &str, forms: &[(String, Style)], hit: Option<K>) -> Option<Self>
    where
        K: Clone,
    {
        let forms: Vec<Vec<Piece<K>>> = forms
            .iter()
            .filter(|(text, _)| !text.is_empty())
            .map(|(text, style)| vec![Piece::new(text.clone(), *style, hit.clone())])
            .collect();
        (!forms.is_empty()).then(|| Self {
            kind: WidgetKind::Contributed,
            name: Some(name.to_string()),
            forms,
        })
    }

    /// Display columns of form `form` (the last form when past it).
    fn width(&self, form: usize) -> usize {
        self.form(form).iter().map(|piece| piece.text.width()).sum()
    }

    fn form(&self, form: usize) -> &[Piece<K>] {
        let last = self.forms.len().saturating_sub(1);
        self.forms.get(form.min(last)).map_or(&[], Vec::as_slice)
    }

    /// `N halts prevented`, then `N halts`; the count in the success color once
    /// any halt was prevented, muted before.
    pub fn halts(indicators: &SessionIndicatorsViewModel, theme: &Theme) -> Self {
        let color = if indicators.halts_prevented > 0 {
            theme.success
        } else {
            theme.muted
        };
        let style = Style::default().fg(color);
        Self {
            kind: WidgetKind::Halts,
            name: None,
            forms: vec![
                vec![Piece::new(indicators.halts_label(), style, None)],
                vec![Piece::new(indicators.halts_label_compact(), style, None)],
            ],
        }
    }

    /// `N changes recorded · S MB`, then `N changes · S MB`, then `N changes`; `None`
    /// when the session takes no snapshots (SVSB-AREQ1).
    pub fn changes(indicators: &SessionIndicatorsViewModel, theme: &Theme) -> Option<Self> {
        if !indicators.shows_changes() {
            return None;
        }
        let style = Style::default().fg(theme.text);
        Some(Self {
            kind: WidgetKind::Changes,
            name: None,
            forms: vec![
                vec![Piece::new(indicators.changes_label(), style, None)],
                vec![Piece::new(
                    indicators.changes_label_compact(true),
                    style,
                    None,
                )],
                vec![Piece::new(
                    indicators.changes_label_compact(false),
                    style,
                    None,
                )],
            ],
        })
    }

    /// The session cost `$12.34` (SVSB-AREQ6), or `~$12.34` when it is the
    /// API-equivalent figure standing in for a real cost the account does
    /// not have yet; the value in the text color, the `~` muted (§ Colors).
    /// A click on it opens the cost popup.
    pub fn cost(segment: &CostSegment, theme: &Theme, hit: K) -> Self
    where
        K: Clone,
    {
        Self {
            kind: WidgetKind::Cost,
            name: None,
            forms: vec![approximate_pieces(
                segment.approximate,
                &segment.total,
                theme,
                hit,
            )],
        }
    }

    /// The spending rate `$4.20/h` (SVSB-AREQ10), styled as the cost; a
    /// click on it opens the cost popup.
    pub fn cost_rate(segment: &CostSegment, theme: &Theme, hit: K) -> Self
    where
        K: Clone,
    {
        Self {
            kind: WidgetKind::CostRate,
            name: None,
            forms: vec![approximate_pieces(
                segment.approximate,
                &segment.rate,
                theme,
                hit,
            )],
        }
    }

    /// The runway `⟳ 1h40m` or `⟳ resets 2h` (SVSB-AREQ7), as the hub served
    /// it and [`crate::view_model::account_popup::runway_segment`] worded it,
    /// in the text color, the warning color under 30 minutes and the error
    /// color while the account is limited (§ Colors); a click on it opens the
    /// account popup. It has the one form: its compact label is the same.
    pub fn runway(
        segment: &crate::view_model::account_popup::RunwaySegment,
        theme: &Theme,
        hit: K,
    ) -> Self {
        use crate::view_model::account_popup::RunwayTone;
        let color = match segment.tone {
            RunwayTone::Normal => theme.text,
            RunwayTone::Warning => theme.warning,
            RunwayTone::Error => theme.error,
        };
        Self {
            kind: WidgetKind::Runway,
            name: None,
            forms: vec![vec![Piece::new(
                segment.text.clone(),
                Style::default().fg(color),
                Some(hit),
            )]],
        }
    }

    /// `N% ctx`, colored by [`context_color`]; a click on it opens the
    /// context breakdown (SVSB-AREQ3).
    pub fn context(percent: u8, theme: &Theme, hit: K) -> Self {
        Self {
            kind: WidgetKind::Context,
            name: None,
            forms: vec![vec![Piece::new(
                format!("{percent}% ctx"),
                Style::default().fg(context_color(percent, theme)),
                Some(hit),
            )]],
        }
    }

    /// The switch affordance `full`, then its short form `short`
    /// (`<destination> TUI`), in the accent color; a click on it flips views.
    /// `None` for an empty label.
    pub fn switch(full: &str, short: &str, theme: &Theme, hit: K) -> Option<Self>
    where
        K: Clone,
    {
        let full = full.trim();
        if full.is_empty() {
            return None;
        }
        let style = Style::default().fg(theme.accent);
        let mut forms = vec![vec![Piece::new(full, style, Some(hit.clone()))]];
        let short = short.trim();
        if !short.is_empty() && short != full {
            forms.push(vec![Piece::new(short, style, Some(hit))]);
        }
        Some(Self::built_in(WidgetKind::Switch, forms))
    }

    /// The passive ACP label (or a joined session's read-only banner), muted
    /// and without a hit zone. `None` for an empty label.
    pub fn acp(label: &str, theme: &Theme) -> Option<Self> {
        let label = label.trim();
        (!label.is_empty()).then(|| Self {
            kind: WidgetKind::Acp,
            name: None,
            forms: vec![vec![Piece::new(
                label,
                Style::default().fg(theme.muted),
                None,
            )]],
        })
    }

    /// The leader caption's forms, widest first — `<leader> to execute AH
    /// commands`, `<leader> AH commands`, `<leader>` — in the accent color; a
    /// click on it enters leader mode. Empty forms are skipped; `None` when
    /// every form is empty (the leader has no binding).
    pub fn leader(forms: &[&str], theme: &Theme, hit: K) -> Option<Self>
    where
        K: Clone,
    {
        let style = Style::default().fg(theme.accent);
        let forms: Vec<Vec<Piece<K>>> = forms
            .iter()
            .map(|form| form.trim())
            .filter(|form| !form.is_empty())
            .map(|form| vec![Piece::new(form, style, Some(hit.clone()))])
            .collect();
        (!forms.is_empty()).then_some(Self::built_in(WidgetKind::Leader, forms))
    }

    /// The inbox segment `‹ N ›`: `‹` and `›` are click targets for the
    /// previous and next item (LRK-AREQ7).
    pub fn inbox(count: usize, theme: &Theme, prev: K, next: K) -> Self {
        let style = Style::default().fg(theme.text);
        Self {
            kind: WidgetKind::Inbox,
            name: None,
            forms: vec![vec![
                Piece::new("\u{2039}", style, Some(prev)),
                Piece::new(format!(" {count} "), style, None),
                Piece::new("\u{203a}", style, Some(next)),
            ]],
        }
    }
}

/// The contributed widgets `template` names that are shown at the moment
/// (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets), each drawn in
/// its forms' theme roles; one whose plugin declared an action is a click
/// target `hit(index)`, `index` being its place among the template's
/// contributed names. A widget that is not shown is `None`: it takes no space.
pub fn contributed_status_widgets<K: Clone>(
    template: &StatusTemplate,
    contributed: &crate::view_model::contributed_widgets::ContributedWidgets,
    theme: &Theme,
    hit: impl Fn(usize) -> K,
) -> Vec<Option<StatusWidget<K>>> {
    template
        .contributed_names()
        .enumerate()
        .map(|(index, name)| {
            let widget = contributed.shown(name)?;
            let forms: Vec<(String, Style)> = widget
                .forms
                .iter()
                .map(|(text, role)| {
                    (
                        text.clone(),
                        Style::default().fg(crate::view_model::contributed_widgets::role_color(
                            *role, theme,
                        )),
                    )
                })
                .collect();
            StatusWidget::contributed(name, &forms, widget.action.as_ref().map(|_| hit(index)))
        })
        .collect()
}

/// A figure with the muted `~` of an approximate one before it, both in the
/// figure's hit zone.
fn approximate_pieces<K: Clone>(
    approximate: bool,
    value: &str,
    theme: &Theme,
    hit: K,
) -> Vec<Piece<K>> {
    let mut pieces = Vec::with_capacity(2);
    if approximate {
        pieces.push(Piece::new(
            "~",
            Style::default().fg(theme.muted),
            Some(hit.clone()),
        ));
    }
    pieces.push(Piece::new(
        value,
        Style::default().fg(theme.text),
        Some(hit),
    ));
    pieces
}

/// A view's status row: its widgets in template order, the first `spacer`
/// of them forming the left group and the rest the right-aligned group
/// (§ Layout), with the `gutter`'s blank columns at its two ends (§ Gutters),
/// and the user's drop order when one is configured (§ "When the row is too
/// narrow").
#[derive(Debug, Clone)]
pub struct StatusRow<K> {
    pub gutter: Gutter,
    pub widgets: Vec<StatusWidget<K>>,
    pub spacer: usize,
    /// `tui.status-bar.drop-order`: replaces steps 6 to 12 when set.
    pub drop_order: Option<Vec<TemplateEntry>>,
}

impl<K> StatusRow<K> {
    /// A row of `left` and `right`, each in template order, with `gutter`
    /// (a column count gives the same gutter at both ends). Widgets that are
    /// not shown at the moment are simply left out (`None`), taking no space
    /// and no separator.
    pub fn new(
        gutter: impl Into<Gutter>,
        left: impl IntoIterator<Item = Option<StatusWidget<K>>>,
        right: impl IntoIterator<Item = Option<StatusWidget<K>>>,
    ) -> Self {
        let mut widgets: Vec<_> = left.into_iter().flatten().collect();
        let spacer = widgets.len();
        widgets.extend(right.into_iter().flatten());
        Self {
            gutter: gutter.into(),
            widgets,
            spacer,
            drop_order: None,
        }
    }

    /// The row `template` lays out from `available`, the widgets the view
    /// shows at the moment (SVSB-AREQ8, § Layout): each template entry takes
    /// the available widget it names, in the template's order; a widget the
    /// view does not supply (not shown at the moment, or meaningless in this
    /// view) takes no space and no separator, and one the template does not
    /// name is not shown. Widgets before `{spacer}` form the left group;
    /// without a spacer every widget is in it.
    pub fn from_template(
        gutter: impl Into<Gutter>,
        template: &StatusTemplate,
        available: impl IntoIterator<Item = Option<StatusWidget<K>>>,
    ) -> Self {
        let mut available: Vec<Option<StatusWidget<K>>> =
            available.into_iter().filter(Option::is_some).collect();
        let mut widgets = Vec::new();
        let mut spacer = None;
        for entry in template.entries() {
            if *entry == TemplateEntry::Spacer {
                spacer = Some(widgets.len());
                continue;
            }
            if let Some(widget) = available
                .iter_mut()
                .find(|widget| widget.as_ref().is_some_and(|widget| widget.is(entry)))
                .and_then(Option::take)
            {
                widgets.push(widget);
            }
        }
        Self {
            gutter: gutter.into(),
            spacer: spacer.unwrap_or(widgets.len()),
            widgets,
            drop_order: None,
        }
    }

    /// The row with `tui.status-bar.drop-order` (`None`: the default order).
    pub fn with_drop_order(mut self, drop_order: Option<&[TemplateEntry]>) -> Self {
        self.drop_order = drop_order.map(<[TemplateEntry]>::to_vec);
        self
    }
}

/// How far a narrowing step takes a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// To its form at this index (its last form when it has fewer).
    Form(usize),
    /// Off the row.
    Dropped,
}

/// Steps 1 to 5 of § "When the row is too narrow", which shorten widgets
/// before any widget gives up its space; the user's drop order does not
/// replace them.
const SHORTENING_STEPS: &[&[(WidgetKind, Level)]] = &[
    // 1. The leader caption shortens to `<leader> AH commands`.
    &[(WidgetKind::Leader, Level::Form(1))],
    // 2. The switch affordance shortens to `<destination> TUI`.
    &[(WidgetKind::Switch, Level::Form(1))],
    // 3. The halts and changes labels take their compact forms.
    &[
        (WidgetKind::Halts, Level::Form(1)),
        (WidgetKind::Changes, Level::Form(1)),
    ],
    // 4. The changes segment drops its disk size.
    &[(WidgetKind::Changes, Level::Form(2))],
    // 5. The leader caption shortens to `<leader>`.
    &[(WidgetKind::Leader, Level::Form(2))],
];

/// Steps 7 to 12 of § "When the row is too narrow": the built-in widgets
/// that give up their space, in order, after the contributed ones (step 6).
const DEFAULT_DROP_ORDER: &[WidgetKind] = &[
    // 7. The spending rate.
    WidgetKind::CostRate,
    // 8. The runway.
    WidgetKind::Runway,
    // 9. The shared badge.
    WidgetKind::Shared,
    // 10. The changes segment, then the halts segment.
    WidgetKind::Changes,
    WidgetKind::Halts,
    // 11. The cost.
    WidgetKind::Cost,
    // 12. `N% ctx`, last of all.
    WidgetKind::Context,
];

/// The widgets a row too narrow for the shortest forms with no indicator at
/// all gives up, in order, each time laying the rest out afresh in the room
/// left (§ "When the row is too narrow").
const GIVE_UP_ORDER: [WidgetKind; 3] = [WidgetKind::Switch, WidgetKind::Inbox, WidgetKind::Leader];

/// The form each widget of a row is drawn in; `None` for a widget given up.
type Plan = Vec<Option<usize>>;

/// One narrowing step: the widgets it takes, by their index in the row, and
/// how far.
type Step = Vec<(usize, Level)>;

/// The separator drawn between two adjacent widgets of a group.
fn separator(left: WidgetKind, right: WidgetKind) -> &'static str {
    if left.is_docked() || right.is_docked() {
        DOCKED_SEPARATOR
    } else {
        WIDGET_SEPARATOR
    }
}

/// The shown widgets of `group` with the form each is drawn in.
fn shown<'r, K>(
    widgets: &'r [StatusWidget<K>],
    plan: &'r [Option<usize>],
) -> impl Iterator<Item = (&'r StatusWidget<K>, usize)> + 'r {
    widgets
        .iter()
        .zip(plan)
        .filter_map(|(widget, form)| form.map(|form| (widget, form)))
}

/// Display columns a group takes, separators included.
fn group_width<K>(widgets: &[StatusWidget<K>], plan: &[Option<usize>]) -> usize {
    let mut width = 0;
    let mut previous: Option<WidgetKind> = None;
    for (widget, form) in shown(widgets, plan) {
        if let Some(previous) = previous {
            width += separator(previous, widget.kind).width();
        }
        width += widget.width(form);
        previous = Some(widget.kind);
    }
    width
}

/// Display columns the row takes under `plan`: both gutters, both groups and
/// the narrowest spacer when both groups show something.
fn row_width<K>(row: &StatusRow<K>, plan: &[Option<usize>]) -> usize {
    let (left, right) = row.widgets.split_at(row.spacer);
    let (left_plan, right_plan) = plan.split_at(row.spacer);
    let left = group_width(left, left_plan);
    let right = group_width(right, right_plan);
    let spacer = if left > 0 && right > 0 { MIN_SPACER } else { 0 };
    usize::from(row.gutter.left) + left + spacer + right + usize::from(row.gutter.right)
}

/// The steps that shorten, then drop, the contributed widgets at `indices`
/// (step 6): each takes its shorter forms one at a time, the rightmost
/// first, then each drops, the rightmost first.
fn contributed_steps<K>(row: &StatusRow<K>, indices: &[usize]) -> Vec<Step> {
    let mut steps = Vec::new();
    for &index in indices.iter().rev() {
        for form in 1..row.widgets[index].forms.len() {
            steps.push(vec![(index, Level::Form(form))]);
        }
    }
    steps.extend(indices.iter().rev().map(|&index| vec![(index, Level::Dropped)]));
    steps
}

/// The narrowing steps of `row`, in order (§ "When the row is too narrow"):
/// steps 1 to 5, then the contributed widgets (step 6) and steps 7 to 12 —
/// or, with a drop order, every widget of steps 6 to 12 the order does not
/// list (in the default order), then the listed ones in the user's order,
/// a contributed one taking its shorter forms before it drops.
fn narrowing_steps<K>(row: &StatusRow<K>) -> Vec<Step> {
    let indices_of = |kind: WidgetKind| -> Vec<usize> {
        (0..row.widgets.len())
            .filter(|&index| row.widgets[index].kind == kind)
            .collect()
    };
    let drops = |indices: Vec<usize>| -> Vec<Step> {
        indices.into_iter().map(|index| vec![(index, Level::Dropped)]).collect()
    };
    let mut steps: Vec<Step> = SHORTENING_STEPS
        .iter()
        .map(|step| {
            step.iter()
                .flat_map(|&(kind, level)| indices_of(kind).into_iter().map(move |i| (i, level)))
                .collect()
        })
        .collect();
    let listed = |index: usize| -> bool {
        row.drop_order
            .as_deref()
            .is_some_and(|order| order.iter().any(|entry| row.widgets[index].is(entry)))
    };
    let unlisted_contributed: Vec<usize> = indices_of(WidgetKind::Contributed)
        .into_iter()
        .filter(|&index| !listed(index))
        .collect();
    steps.extend(contributed_steps(row, &unlisted_contributed));
    for &kind in DEFAULT_DROP_ORDER {
        steps.extend(drops(
            indices_of(kind).into_iter().filter(|&index| !listed(index)).collect(),
        ));
    }
    for entry in row.drop_order.as_deref().unwrap_or_default() {
        let indices: Vec<usize> =
            (0..row.widgets.len()).filter(|&index| row.widgets[index].is(entry)).collect();
        match entry {
            TemplateEntry::Contributed(_) => steps.extend(contributed_steps(row, &indices)),
            _ => steps.extend(drops(indices)),
        }
    }
    steps.retain(|step| !step.is_empty());
    steps
}

/// Apply one narrowing step to `plan`.
fn narrow<K>(row: &StatusRow<K>, plan: &mut Plan, step: &[(usize, Level)]) {
    for &(index, level) in step {
        let widget = &row.widgets[index];
        let form = &mut plan[index];
        *form = match (level, *form) {
            (_, None) | (Level::Dropped, _) => None,
            // A step never widens a widget an earlier step narrowed.
            (Level::Form(next), Some(current)) => {
                Some(current.max(next.min(widget.forms.len().saturating_sub(1))))
            }
        };
    }
}

/// The widest plan for `row` that fits `width` columns: every widget in its
/// widest form, then each narrowing step in turn ([`narrowing_steps`]); when
/// even the last step does not fit, the next widget of [`GIVE_UP_ORDER`] is
/// given up and the steps run again for the rest. A row too narrow for
/// anything shows nothing.
fn plan_row<K>(row: &StatusRow<K>, width: usize) -> Plan {
    let steps = narrowing_steps(row);
    let mut present = vec![true; row.widgets.len()];
    for give_up in std::iter::once(None).chain(GIVE_UP_ORDER.iter().copied().map(Some)) {
        if let Some(kind) = give_up {
            for (widget, present) in row.widgets.iter().zip(present.iter_mut()) {
                if widget.kind == kind {
                    *present = false;
                }
            }
        }
        let mut plan: Plan = present.iter().map(|&present| present.then_some(0)).collect();
        if row_width(row, &plan) <= width {
            return plan;
        }
        for step in &steps {
            narrow(row, &mut plan, step);
            if row_width(row, &plan) <= width {
                return plan;
            }
        }
    }
    vec![None; row.widgets.len()]
}

/// Lay a group's shown widgets out as spans starting at column `x`, pushing
/// the hit zone of every piece that has one with the rect it is drawn in.
fn push_group<K: Clone>(
    spans: &mut Vec<Span<'static>>,
    hits: &mut Vec<(K, Rect)>,
    widgets: &[StatusWidget<K>],
    plan: &[Option<usize>],
    mut x: u16,
    y: u16,
    theme: &Theme,
) {
    let mut previous: Option<WidgetKind> = None;
    for (widget, form) in shown(widgets, plan) {
        if let Some(previous) = previous {
            let sep = separator(previous, widget.kind);
            spans.push(Span::styled(sep, Style::default().fg(theme.border)));
            x = x.saturating_add(columns(sep));
        }
        for piece in widget.form(form) {
            let width = columns(&piece.text);
            if let Some(hit) = &piece.hit {
                hits.push((
                    hit.clone(),
                    Rect {
                        x,
                        y,
                        width,
                        height: 1,
                    },
                ));
            }
            spans.push(Span::styled(piece.text.clone(), piece.style));
            x = x.saturating_add(width);
        }
        previous = Some(widget.kind);
    }
}

fn columns(text: &str) -> u16 {
    u16::try_from(text.width()).unwrap_or(u16::MAX)
}

/// Render `row` into `area` (one row): the left group after the left gutter,
/// the right group right-aligned before the right gutter, each widget in the
/// widest form that lets the row fit (see [`plan_row`]). Every label is drawn
/// whole or not at all.
///
/// Returns the hit zone and drawn rect of every shown piece that carries
/// one, left to right, for the caller to register.
pub fn render_status_row<K: Clone>(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: &Theme,
    row: &StatusRow<K>,
) -> Vec<(K, Rect)> {
    let width = usize::from(area.width);
    let plan = plan_row(row, width);
    let (left, right) = row.widgets.split_at(row.spacer);
    let (left_plan, right_plan) = plan.split_at(row.spacer);
    let left_width = group_width(left, left_plan);
    let right_width = group_width(right, right_plan);
    let (gutter_left, gutter_right) = (usize::from(row.gutter.left), usize::from(row.gutter.right));

    let mut spans = Vec::new();
    let mut hits = Vec::new();
    // `plan_row` guarantees the groups fit beside both gutters; on a row too
    // narrow for the gutters themselves nothing is shown and it stays blank.
    if left_width + right_width > 0 {
        spans.push(Span::raw(" ".repeat(gutter_left)));
        push_group(
            &mut spans,
            &mut hits,
            left,
            left_plan,
            area.x.saturating_add(row.gutter.left),
            area.y,
            theme,
        );
        let spacer = width.saturating_sub(gutter_left + left_width + right_width + gutter_right);
        spans.push(Span::raw(" ".repeat(spacer)));
        let right_x = area
            .x
            .saturating_add(u16::try_from(gutter_left + left_width + spacer).unwrap_or(u16::MAX));
        push_group(
            &mut spans, &mut hits, right, right_plan, right_x, area.y, theme,
        );
        spans.push(Span::raw(" ".repeat(gutter_right)));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        area,
    );
    hits
}

/// The left group of `widgets` (no gutter) as styled spans, narrowed by the
/// same steps as the row until it is at most `max_width` columns wide; empty
/// when nothing fits. For overlays that keep the row's left group beside text
/// of their own, such as the native exit-confirmation prompt (§ Overlays that
/// replace the row).
pub fn fitted_left_group_spans<K: Clone>(
    widgets: Vec<StatusWidget<K>>,
    theme: &Theme,
    max_width: usize,
) -> Vec<Span<'static>> {
    let row = StatusRow {
        gutter: Gutter::both(0),
        spacer: widgets.len(),
        widgets,
        drop_order: None,
    };
    let plan = plan_row(&row, max_width);
    let mut spans = Vec::new();
    let mut hits = Vec::new();
    push_group(&mut spans, &mut hits, &row.widgets, &plan, 0, 0, theme);
    spans
}

/// Draw the live recorder's relay notice (`specs/ah-agent-record.md` § "Relay
/// guarantees"), `⚠ <notice>`, at the left edge of the status row `area`
/// after the row's left gutter `inset`, in the warning color, and return the rest of the
/// row for the widgets. The notice has priority over every widget: on a row
/// too narrow for both it keeps the whole row, clipped at its end
/// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow").
pub fn render_relay_notice(
    frame: &mut Frame<'_>,
    area: Rect,
    notice: &str,
    theme: &Theme,
    inset: u16,
) -> Rect {
    let text = format!("{}\u{26a0} {notice}", " ".repeat(usize::from(inset)));
    let width = columns(&text).min(area.width);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(theme.warning).add_modifier(ratatui::style::Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.bg)),
        Rect { width, ..area },
    );
    // The row laid out in the rest keeps its own gutter, which sets its
    // widgets off from the notice.
    Rect {
        x: area.x + width,
        width: area.width - width,
        ..area
    }
}

#[cfg(test)]
mod tests {
    //! Render tests of the status row's layout and narrow-width degradation
    //! (`specs/Session-Viewer-Status-Bar.md` § Layout, § "When the row is too
    //! narrow"). Each test draws the row alone into a one-row `TestBackend`;
    //! the views' own rows are covered by `tests/status_row_layout.rs`.

    use super::*;
    use crate::view_model::session_indicators::FsSnapshotMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const MIB: u64 = 1024 * 1024;
    const CAPTION: &str = "Ctrl+6 to execute AH commands";
    const CAPTION_SHORT: &str = "Ctrl+6 AH commands";
    const CAPTION_KEY: &str = "Ctrl+6";
    const SWITCH: &str = "F4 Switch to AH TUI";
    const SWITCH_SHORT: &str = "AH TUI";

    /// 3 halts, 5 changes / 412 MB.
    fn indicators(snapshots: FsSnapshotMode) -> SessionIndicatorsViewModel {
        SessionIndicatorsViewModel::derive(3, 5, 412 * MIB, snapshots)
    }

    /// A row of every widget the views use: inbox (optional), halts, changes,
    /// then `45% ctx`, the switch affordance and the leader caption.
    fn full_row(inset: u16, inbox: bool, snapshots: FsSnapshotMode) -> StatusRow<&'static str> {
        let theme = Theme::default();
        let vm = indicators(snapshots);
        StatusRow::new(
            inset,
            [
                inbox.then(|| StatusWidget::inbox(3, &theme, "prev", "next")),
                Some(StatusWidget::halts(&vm, &theme)),
                StatusWidget::changes(&vm, &theme),
            ],
            [
                Some(StatusWidget::context(45, &theme, "context")),
                StatusWidget::switch(SWITCH, SWITCH_SHORT, &theme, "switch"),
                StatusWidget::leader(&[CAPTION, CAPTION_SHORT, CAPTION_KEY], &theme, "leader"),
            ],
        )
    }

    /// Render `row` at `width`; the row as display cells (one `String` per
    /// buffer cell, so wide glyphs keep their column) and the hit zones.
    fn render(
        width: u16,
        row: &StatusRow<&'static str>,
    ) -> (Vec<String>, Vec<(&'static str, Rect)>) {
        let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("terminal");
        let mut hits = Vec::new();
        terminal
            .draw(|f| hits = render_status_row(f, f.area(), &Theme::default(), row))
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells = (0..width).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        (cells, hits)
    }

    fn text(cells: &[String]) -> String {
        cells.concat()
    }

    /// The row with runs of spaces collapsed, for order-of-widgets checks.
    fn words(cells: &[String]) -> String {
        text(cells).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn text_at(cells: &[String], rect: Rect) -> String {
        cells[rect.x as usize..(rect.x + rect.width) as usize].concat()
    }

    /// Every word the row may legitimately show. A word that is not in this
    /// set is a label cut mid-way (e.g. `recor`, `Cont`, `halt`).
    fn vocabulary() -> Vec<String> {
        let vm = indicators(FsSnapshotMode::Enabled);
        let all = format!(
            "{} {} 45% ctx {SWITCH} {CAPTION} \u{2022} \u{2039} 3 \u{203a}",
            vm.halts_label(),
            vm.changes_label(),
        );
        all.split_whitespace().map(str::to_string).collect()
    }

    /// At every width from 1 to 210 columns, for both gutters, with and
    /// without the inbox and snapshots: no word is cut, the gutters stay
    /// blank, and every hit zone covers exactly its piece's text.
    #[test]
    fn status_row_never_cuts_a_word_and_keeps_its_gutters() {
        let vocab = vocabulary();
        for inset in [1u16, 2] {
            for inbox in [false, true] {
                for snapshots in [FsSnapshotMode::Enabled, FsSnapshotMode::Disabled] {
                    let row = full_row(inset, inbox, snapshots);
                    for width in 1..=210u16 {
                        let (cells, hits) = render(width, &row);
                        for word in text(&cells).split_whitespace() {
                            assert!(
                                vocab.iter().any(|v| v == word),
                                "width {width}: word {word:?} cut: {:?}",
                                words(&cells)
                            );
                        }
                        let inset = usize::from(inset).min(cells.len());
                        assert!(
                            cells[..inset].iter().all(|c| c == " ")
                                && cells[cells.len() - inset..].iter().all(|c| c == " "),
                            "width {width}: the gutters stay blank: {:?}",
                            text(&cells)
                        );
                        for (hit, rect) in &hits {
                            let expected: &[&str] = match *hit {
                                "switch" => &[SWITCH, SWITCH_SHORT],
                                "leader" => &[CAPTION, CAPTION_SHORT, CAPTION_KEY],
                                "prev" => &["\u{2039}"],
                                "next" => &["\u{203a}"],
                                "context" => &["45% ctx"],
                                other => panic!("unexpected hit zone {other}"),
                            };
                            assert!(
                                expected.contains(&text_at(&cells, *rect).as_str()),
                                "width {width}: hit zone {hit} covers {:?}",
                                text_at(&cells, *rect)
                            );
                        }
                    }
                }
            }
        }
    }

    /// The narrowing order of § "When the row is too narrow", widest to
    /// narrowest, with a gutter of 1 and no inbox: the leader caption
    /// shortens, then the switch affordance, then the halts and changes take
    /// their compact forms, the changes its disk size off, the caption its
    /// key-only form; then the changes and halts segments drop and
    /// `N% ctx` last. A row too narrow for that gives up the switch
    /// affordance and lays the rest out afresh, then the caption.
    #[test]
    fn status_row_narrows_in_the_specified_order() {
        let row = full_row(1, false, FsSnapshotMode::Enabled);
        let halts = "3 halts prevented";
        let changes = "5 changes recorded \u{00B7} 412 MB";
        let compact = "3 halts \u{2022} 5 changes \u{00B7} 412 MB";
        let cases: &[(u16, String)] = &[
            (
                125,
                format!("{halts} \u{2022} {changes} 45% ctx {SWITCH} {CAPTION}"),
            ),
            (
                109,
                format!("{halts} \u{2022} {changes} 45% ctx {SWITCH} {CAPTION_SHORT}"),
            ),
            (
                98,
                format!("{halts} \u{2022} {changes} 45% ctx {SWITCH_SHORT} {CAPTION_SHORT}"),
            ),
            (
                85,
                format!("{compact} 45% ctx {SWITCH_SHORT} {CAPTION_SHORT}"),
            ),
            (
                66,
                format!("3 halts \u{2022} 5 changes 45% ctx {SWITCH_SHORT} {CAPTION_SHORT}"),
            ),
            (
                57,
                format!("3 halts \u{2022} 5 changes 45% ctx {SWITCH_SHORT} {CAPTION_KEY}"),
            ),
            (45, format!("3 halts 45% ctx {SWITCH_SHORT} {CAPTION_KEY}")),
            (33, format!("45% ctx {SWITCH_SHORT} {CAPTION_KEY}")),
            (16, format!("{SWITCH_SHORT} {CAPTION_KEY}")),
            // Too narrow for the switch affordance: it is given up and the
            // rest lays out afresh in the room left.
            (15, CAPTION_KEY.to_string()),
            (8, CAPTION_KEY.to_string()),
            // Too narrow for the caption too: given up as well.
            (7, String::new()),
        ];
        for (width, expected) in cases {
            let (cells, _) = render(*width, &row);
            assert_eq!(&words(&cells), expected, "width {width}");
        }
    }

    /// Without snapshots there is no changes segment at any width
    /// (SVSB-AREQ1), and the halts segment narrows as before.
    #[test]
    fn status_row_without_snapshots_shows_no_changes_segment() {
        let row = full_row(1, false, FsSnapshotMode::Disabled);
        for width in 1..=210u16 {
            let (cells, _) = render(width, &row);
            let text = text(&cells);
            assert!(!text.contains("changes"), "width {width}: {text:?}");
            assert!(
                !text.contains("changes recorded"),
                "width {width}: {text:?}"
            );
        }
        let (cells, _) = render(130, &row);
        assert_eq!(
            words(&cells),
            format!("3 halts prevented 45% ctx {SWITCH} {CAPTION}")
        );
    }

    /// The groups' exact geometry: the left group starts after the gutter,
    /// the last docked widget ends before the gutter, widgets of a group are
    /// separated by ` • `, docked ones by two spaces.
    #[test]
    fn status_row_places_groups_and_separators_exactly() {
        for inset in [1u16, 2] {
            let row = full_row(inset, true, FsSnapshotMode::Enabled);
            let (cells, _) = render(160, &row);
            let pad = " ".repeat(usize::from(inset));
            let left = format!(
                "{pad}\u{2039} 3 \u{203a} \u{2022} 3 halts prevented \u{2022} \
                 5 changes recorded \u{00B7} 412 MB"
            );
            let right = format!("45% ctx  {SWITCH}  {CAPTION}{pad}");
            let spacer = 160 - left.width() - right.width();
            assert_eq!(
                text(&cells),
                format!("{left}{}{right}", " ".repeat(spacer)),
                "inset {inset}"
            );
        }
    }

    /// A gutter measured or configured differently at the two ends
    /// (SVSB-AREQ5): the left group starts after the left one, the right
    /// group ends before the right one, and the row's width budget counts
    /// both.
    #[test]
    fn status_row_keeps_different_gutters_at_its_two_ends() {
        for (left, right) in [(0u16, 3u16), (3, 0), (4, 1)] {
            let mut row = full_row(0, false, FsSnapshotMode::Enabled);
            row.gutter = Gutter { left, right };
            let (cells, _) = render(160, &row);
            let text = text(&cells);
            let first = cells.iter().position(|c| c != " ").expect("drawn");
            let last = cells.iter().rposition(|c| c != " ").expect("drawn");
            assert_eq!(first, usize::from(left), "{text}");
            assert_eq!(last, 160 - 1 - usize::from(right), "{text}");
            assert!(text.trim_end().ends_with(CAPTION), "{text}");
        }
        // The narrowing counts both gutters: the full row needs exactly its
        // groups, the narrowest spacer and the two gutters.
        let mut row = full_row(0, false, FsSnapshotMode::Enabled);
        let plain = row_width(&row, &vec![Some(0); row.widgets.len()]);
        row.gutter = Gutter { left: 1, right: 3 };
        assert_eq!(
            row_width(&row, &vec![Some(0); row.widgets.len()]),
            plain + 4
        );
    }

    /// The configured gutter wins; `"auto"` takes the measurement, and the
    /// table's inset until there is one.
    #[test]
    fn the_resolved_gutter_prefers_the_setting_then_the_measurement() {
        let measured = Some(Gutter { left: 0, right: 1 });
        let fixed = GutterSetting::Fixed(Gutter::both(3));
        assert_eq!(
            resolve_status_row_gutter(fixed, measured, 2),
            Gutter::both(3)
        );
        assert_eq!(
            resolve_status_row_gutter(GutterSetting::Auto, measured, 2),
            Gutter { left: 0, right: 1 }
        );
        assert_eq!(
            resolve_status_row_gutter(GutterSetting::Auto, None, 2),
            Gutter::both(2)
        );
    }

    /// The gutter table: Claude Code 2, every other agent and an unknown one 1.
    #[test]
    fn the_gutter_table_gives_claude_code_two_columns() {
        assert_eq!(status_row_inset(Some(AgentSoftware::Claude)), 2);
        for other in [
            AgentSoftware::Codex,
            AgentSoftware::Gemini,
            AgentSoftware::Opencode,
        ] {
            assert_eq!(status_row_inset(Some(other)), 1, "{other:?}");
        }
        assert_eq!(status_row_inset(None), DEFAULT_STATUS_ROW_INSET);
    }

    /// `fitted_left_group_spans` (used by the exit-confirmation prompt) never
    /// exceeds its budget and gives up whole widgets in the row's order.
    #[test]
    fn fitted_left_group_spans_fit_their_budget_by_whole_widgets() {
        let theme = Theme::default();
        let vm = indicators(FsSnapshotMode::Enabled);
        let text = |budget: usize| -> String {
            let widgets: Vec<StatusWidget<()>> = [
                Some(StatusWidget::halts(&vm, &theme)),
                StatusWidget::changes(&vm, &theme),
            ]
            .into_iter()
            .flatten()
            .collect();
            let line = Line::from(fitted_left_group_spans(widgets, &theme, budget));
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
                "3 halts prevented \u{2022} 5 changes recorded \u{00B7} 412 MB",
            ),
            (46, "3 halts \u{2022} 5 changes \u{00B7} 412 MB"),
            (27, "3 halts \u{2022} 5 changes"),
            (18, "3 halts"),
            (6, ""),
        ];
        for &(budget, expected) in cases {
            assert_eq!(text(budget), expected, "budget {budget}");
        }
    }

    /// The native live recorder's default template with the cost segments
    /// (`{cost} {cost-rate} {context} {halts} {changes} {spacer} {leader}`:
    /// spend, context, halts prevented, changes recorded, the WebUI
    /// instructions card's order), Claude Code's gutter of 2.
    fn cost_row(approximate: bool) -> StatusRow<&'static str> {
        let theme = Theme::default();
        let vm = indicators(FsSnapshotMode::Enabled);
        let segment = CostSegment {
            approximate,
            total: "$3.12".to_string(),
            rate: "$4.20/h".to_string(),
        };
        StatusRow::new(
            2,
            [
                Some(StatusWidget::cost(&segment, &theme, "cost")),
                Some(StatusWidget::cost_rate(&segment, &theme, "cost")),
                Some(StatusWidget::context(45, &theme, "context")),
                Some(StatusWidget::halts(&vm, &theme)),
                StatusWidget::changes(&vm, &theme),
            ],
            [StatusWidget::leader(
                &[CAPTION, CAPTION_SHORT, CAPTION_KEY],
                &theme,
                "leader",
            )],
        )
    }

    /// SVSB-AREQ6, SVSB-AREQ10, § Layout: the cost and the spending rate
    /// lead the row, then `N% ctx`, the halts and the changes (the WebUI
    /// instructions card's order), separated by `•`, at 202 and 120 columns
    /// in full; at 98 the halts and changes take their compact forms first
    /// (steps 1 to 3). Below that the steps of § "When the row is too
    /// narrow" give the segments up in their places: the spending rate at
    /// step 7 (after the leader's key-only form, before the changes and
    /// halts), the cost at step 11 (after the halts, before `N% ctx`).
    #[test]
    fn the_cost_segments_render_and_drop_in_their_order() {
        let row = cost_row(false);
        let halts = "3 halts prevented";
        let changes = "5 changes recorded \u{00B7} 412 MB";
        let cases: &[(u16, String)] = &[
            (
                202,
                format!(
                    "$3.12 \u{2022} $4.20/h \u{2022} 45% ctx \u{2022} {halts} \u{2022} {changes} {CAPTION}"
                ),
            ),
            (
                120,
                format!(
                    "$3.12 \u{2022} $4.20/h \u{2022} 45% ctx \u{2022} {halts} \u{2022} {changes} {CAPTION}"
                ),
            ),
            (
                98,
                format!(
                    "$3.12 \u{2022} $4.20/h \u{2022} 45% ctx \u{2022} 3 halts \u{2022} 5 changes \u{00B7} 412 MB \
                     {CAPTION_SHORT}"
                ),
            ),
            (
                70,
                format!(
                    "$3.12 \u{2022} $4.20/h \u{2022} 45% ctx \u{2022} 3 halts \u{2022} 5 changes {CAPTION_KEY}"
                ),
            ),
            // 7. The spending rate.
            (
                58,
                format!("$3.12 \u{2022} 45% ctx \u{2022} 3 halts \u{2022} 5 changes {CAPTION_KEY}"),
            ),
            // 10. The changes, then the halts.
            (
                48,
                format!("$3.12 \u{2022} 45% ctx \u{2022} 3 halts {CAPTION_KEY}"),
            ),
            (36, format!("$3.12 \u{2022} 45% ctx {CAPTION_KEY}")),
            // 11. The cost; 12. `N% ctx` last.
            (26, format!("45% ctx {CAPTION_KEY}")),
            (18, CAPTION_KEY.to_string()),
        ];
        for (width, expected) in cases {
            let (cells, hits) = render(*width, &row);
            assert_eq!(&words(&cells), expected, "width {width}");
            // Both segments are the cost popup's click targets, exactly
            // their cells.
            for (hit, rect) in &hits {
                if *hit == "cost" {
                    let text = text_at(&cells, *rect);
                    assert!(
                        text == "$3.12" || text == "$4.20/h",
                        "width {width}: {text:?}"
                    );
                }
            }
        }
        // Each widget, once given up, stays given up at every narrower width,
        // and they go in the order of the steps.
        let gone_below = |needle: &str| -> u16 {
            (1..=202u16)
                .rev()
                .find(|&width| !words(&render(width, &row).0).contains(needle))
                .expect("dropped at some width")
        };
        let order = [
            gone_below("$4.20/h"),
            gone_below("changes"),
            gone_below("halts"),
            gone_below("$3.12"),
            gone_below("45% ctx"),
        ];
        assert!(order.windows(2).all(|pair| pair[0] > pair[1]), "{order:?}");
    }

    /// § Segments, § Colors: an approximate figure reads `~$3.12` and
    /// `~$4.20/h`, the `~` muted and inside the hit zone.
    #[test]
    fn an_approximate_cost_has_a_muted_tilde() {
        let row = cost_row(true);
        let mut terminal = Terminal::new(TestBackend::new(202, 1)).expect("terminal");
        let mut hits = Vec::new();
        terminal
            .draw(|f| hits = render_status_row(f, f.area(), &Theme::default(), &row))
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> = (0..202).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        let text = text(&cells);
        assert!(text.contains("~$3.12 \u{2022} ~$4.20/h"), "{text}");
        let tilde = text.chars().position(|c| c == '~').expect("tilde") as u16;
        assert_eq!(buffer[(tilde, 0)].fg, Theme::default().muted);
        assert_eq!(buffer[(tilde + 1, 0)].fg, Theme::default().text);
        let zones: Vec<String> = hits
            .iter()
            .filter(|(hit, _)| *hit == "cost")
            .map(|(_, rect)| text_at(&cells, *rect))
            .collect();
        assert_eq!(zones, ["~", "$3.12", "~", "$4.20/h"]);
    }

    /// The live recorder's relay notice takes the left edge after the gutter
    /// and leaves the rest of the row to the widgets, which still show
    /// `N% ctx`.
    #[test]
    fn the_relay_notice_takes_the_left_edge_and_keeps_the_row() {
        let row = full_row(2, false, FsSnapshotMode::Enabled);
        let mut terminal = Terminal::new(TestBackend::new(120, 1)).expect("terminal");
        terminal
            .draw(|f| {
                let area = f.area();
                let theme = Theme::default();
                let rest = render_relay_notice(f, area, "terminal not draining", &theme, 2);
                assert!(rest.x > area.x && rest.right() == area.right(), "{rest:?}");
                render_status_row(f, rest, &theme, &row);
            })
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> = (0..120).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        let text = text(&cells);
        assert!(
            text.starts_with("  \u{26a0} terminal not draining "),
            "{text}"
        );
        assert!(words(&cells).contains("45% ctx"), "{text}");
    }
}
