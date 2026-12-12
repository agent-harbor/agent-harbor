// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer's status row, one renderer for every view: the native
//! live recorder and post-record viewer (`view/session_viewer.rs`) and the
//! Agent Activity view (`view/agent_session_view.rs`), so the row stays put
//! across a runtime UI switch (`specs/Session-Viewer-Status-Bar.md`).
//!
//! A view describes its row as a [`StatusRow`]: its widgets in template order
//! in up to three groups, split by the template's `{spacer}`s (§ Layout,
//! SVSB-AREQ14): with the default templates' one spacer, the leader caption
//! and the shortcuts left-aligned and the indicators right-aligned; with two,
//! a centre group centred in the free room between them; and the gutter its
//! agent uses ([`resolve_status_row_gutter`], § Gutters). [`render_status_row`] lays it out at
//! the row's width, shortening labels and then giving up whole widgets in the
//! order of § "When the row is too narrow" ([`narrowing_steps`]: the
//! shortening steps, then whole widgets by priority, SVSB-AREQ15), so no
//! label is ever cut mid-word. Native live recorder of a Claude Code session:
//!
//! ```text
//!   Ctrl+6 then n New conversation • ? All shortcuts • 🔔 3 • Alt+] Next in inbox      Opus 4.7 • $3.12 • 34% ctx • 0 halts prevented
//! ```
//!
//! Each shortcut widget shows the keys that run its command from the user's
//! bindings: a command behind the leader only its post-leader key, a key that
//! needs no leader whole; the leader caption at the left end, the leader
//! widget and the template's text `then` after it, says the post-leader keys
//! follow the leader ([`StatusShortcuts`]). Text a template writes after an
//! entry is drawn with that entry's widget and goes with it (SVSB-AREQ20).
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
use ah_l10n::t;
pub use ah_recorder::screen_gutter::{Gutter, MAX_GUTTER};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::l10n::tr;
use crate::theme::Theme;
use crate::view_model::context_breakdown::CostSegment;
use crate::view_model::session_indicators::SessionIndicatorsViewModel;
use crate::workspace_tools::WorkspaceTool;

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

/// The status-row facts `agent`'s own screen shows at `version`, from the
/// capability model's record (`specs/Agent-Capability-Model.md` ACM-AREQ2):
/// the widgets the native views hide (SVSB-AREQ16). Empty for an unknown
/// agent, an agent with no record, or a version no record covers: with no
/// record, nothing is hidden.
pub fn agent_screen_facts(
    agent: Option<AgentSoftware>,
    version: Option<&str>,
) -> &'static [ah_scenario_format::agent_question::ScreenFact] {
    agent
        .and_then(|agent| ah_scenario_format::agent_question::screen_facts(agent, version))
        .unwrap_or_default()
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
/// Separator after a widget followed by template text (SVSB-AREQ20).
const TEXT_SEPARATOR: &str = " ";
/// The narrowest a spacer between two groups gets, so the groups never read
/// as one.
const MIN_SPACER: usize = 2;

/// The kinds of widget the row lays out (`specs/Session-Viewer-Status-Bar.md`
/// § Configuration, the widget table): every built-in widget, and the
/// widgets Extensions contribute (SVSB-AREQ9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetKind {
    /// `🔔 N`, the bell with the inbox count (LRK-AREQ7, SVSB-AREQ14).
    Inbox,
    /// `Alt+] Next in inbox` (SVSB-AREQ14).
    Next,
    /// `<key> New conversation` (SVSB-AREQ14).
    New,
    /// `<key> All shortcuts` (SVSB-AREQ14).
    Help,
    /// The session's current model (SVSB-AREQ14).
    Model,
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
    /// `t Shell  g Changes  e Editor`, one chip per configured workspace
    /// tool (SVSB-AREQ13, [`StatusWidget::tools`]); with no tool configured
    /// the view supplies none and it takes no space.
    Tools,
    /// `<key> Switch to <destination> TUI` (SVSB-AREQ4).
    Switch,
    /// `<agent> (ACP)`, or the read-only banner of a joined shared session.
    Acp,
    /// The leader key alone, `Ctrl+6` (LRK-AREQ5, SVSB-AREQ14,
    /// SVSB-AREQ20); the default templates write `then` after it.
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
            "next" => Self::Next,
            "new" => Self::New,
            "help" => Self::Help,
            "model" => Self::Model,
            "halts" => Self::Halts,
            "changes" => Self::Changes,
            "cost" => Self::Cost,
            "cost-rate" => Self::CostRate,
            "runway" => Self::Runway,
            "shared" => Self::Shared,
            "context" => Self::Context,
            "tools" => Self::Tools,
            "switch" => Self::Switch,
            "acp" => Self::Acp,
            "leader" => Self::Leader,
            _ => return None,
        })
    }

    /// The name a template gives the widget; `None` for a contributed one,
    /// which has its own.
    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::Inbox => "inbox",
            Self::Next => "next",
            Self::New => "new",
            Self::Help => "help",
            Self::Model => "model",
            Self::Halts => "halts",
            Self::Changes => "changes",
            Self::Cost => "cost",
            Self::CostRate => "cost-rate",
            Self::Runway => "runway",
            Self::Shared => "shared",
            Self::Context => "context",
            Self::Tools => "tools",
            Self::Switch => "switch",
            Self::Acp => "acp",
            Self::Leader => "leader",
            Self::Contributed => return None,
        })
    }

    /// Docked widgets are set off from their neighbours by two spaces instead
    /// of `•` (§ Layout).
    fn is_docked(self) -> bool {
        matches!(self, Self::Switch | Self::Acp | Self::Leader)
    }

    /// The priority the widget has when its template entry writes none
    /// (SVSB-AREQ15, the table of § "When the row is too narrow"; the one
    /// table is `ah_config_types::status_bar_template::default_priority`).
    pub fn default_priority(self) -> u8 {
        use ah_config_types::status_bar_template::{CONTRIBUTED_PRIORITY, default_priority};
        self.name().and_then(default_priority).unwrap_or(CONTRIBUTED_PRIORITY)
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
    /// The view's default template (§ Layout, SVSB-AREQ14, the operator's
    /// decision of 2026-12-02): the leader caption (the leader and the text
    /// `then`, SVSB-AREQ20) first, then the global
    /// leader commands, the inbox widgets and the contextual shortcuts on the
    /// left; one spacer; the indicators at the right edge in the WebUI's
    /// order (the model, the spend: the cost and its rate; context, halts
    /// prevented, changes recorded, the shared badge). No default names the
    /// runway (SVSB-AREQ17). Every entry writes its default priority
    /// (SVSB-AREQ15), so the row gives up widgets in the order it did before
    /// the priorities: the contextual shortcuts first, then the global ones,
    /// then the indicators, the inbox widgets last.
    pub fn default_template_text(self) -> &'static str {
        match self {
            // The live recorder's two views show the same row (SVSB-AREQ1):
            // only the switch affordance's destination differs, and the
            // native live recorder supplies no switch (SVSB-AREQ4).
            Self::NativeLive => {
                "{leader:5} then {new:20} {help:40} {inbox:95} {next:90} {tools:10} {switch:35} \
                 {spacer} {model:75} {cost:80} {cost-rate:50} {context:85} {halts:70} \
                 {changes:65} {shared:60}"
            }
            // The `.ahr` replay viewer is laid out from this template too: it
            // supplies the leader caption, the post-record viewer the switch,
            // and neither shows the other's widget.
            Self::PostRecord => {
                "{leader:5} then {help:40} {tools:10} {switch:35} {spacer} {model:75} {cost:80} \
                 {cost-rate:50} {context:85} {halts:70} {changes:65} {shared:60}"
            }
            Self::Activity => {
                "{leader:5} then {new:20} {help:40} {inbox:95} {next:90} {tools:10} {switch:35} \
                 {acp:30} {spacer} {model:75} {cost:80} {cost-rate:50} {context:85} \
                 {halts:70} {changes:65} {shared:60}"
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

    /// The view's name on the wire, as a status row widget's plugin is told
    /// it (`contribution/open`'s `view`, protocol 1.4,
    /// `specs/Plugin-Framework.md` § Per-viewer slot content): the template
    /// key's suffix.
    pub fn wire_name(self) -> &'static str {
        self.template_key().trim_start_matches("template-")
    }
}

pub use ah_config_types::status_bar_template::{TemplateEntry, TemplateError};

/// A parsed template (SVSB-AREQ8): the widgets in order, each once, with at
/// most two `{spacer}`s, and the priority each entry writes (SVSB-AREQ15)
/// (`ah_config_types::status_bar_template`, the one grammar the
/// configuration loader checks too).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusTemplate {
    entries: Vec<TemplateEntry>,
    /// The priority each entry writes, by index into `entries`.
    priorities: Vec<Option<u8>>,
    /// The text written after each entry (SVSB-AREQ20), by index into
    /// `entries`.
    texts: Vec<Option<String>>,
}

impl StatusTemplate {
    /// Parse a template's text.
    pub fn parse(text: &str) -> Result<Self, TemplateError> {
        ah_config_types::status_bar_template::parse_prioritized_template(text).map(|items| {
            let mut template = Self {
                entries: Vec::with_capacity(items.len()),
                priorities: Vec::with_capacity(items.len()),
                texts: Vec::with_capacity(items.len()),
            };
            for item in items {
                template.entries.push(item.entry);
                template.priorities.push(item.priority);
                template.texts.push(item.text);
            }
            template
        })
    }

    /// The default template of `view` (§ Layout).
    pub fn default_for(view: StatusView) -> Self {
        Self::parse(view.default_template_text()).expect("the default templates parse")
    }

    /// The entries in order.
    pub fn entries(&self) -> &[TemplateEntry] {
        &self.entries
    }

    /// The priority the entry at `index` writes, if any.
    pub fn priority(&self, index: usize) -> Option<u8> {
        self.priorities.get(index).copied().flatten()
    }

    /// The text written after the entry at `index`, if any (SVSB-AREQ20).
    pub fn text(&self, index: usize) -> Option<&str> {
        self.texts.get(index).and_then(Option::as_deref)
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
/// § Configuration): `tui.status-bar.template` and the per-view templates
/// that win over it, as read from the user file. The widgets' priorities are
/// in the templates (SVSB-AREQ15).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusBarLayout {
    pub template: Option<String>,
    pub template_native_live: Option<String>,
    pub template_post_record: Option<String>,
    pub template_activity: Option<String>,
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
    /// A contributed widget's notice (an intent its Extension may not send,
    /// INT-AREQ7) and when it was announced: shown in the relay notice's
    /// place for [`TEMPLATE_NOTICE_DURATION`].
    widget_notice: std::cell::RefCell<Option<(String, std::time::Instant)>>,
}

impl Clone for StatusTemplateState {
    fn clone(&self) -> Self {
        Self {
            layout: self.layout.clone(),
            announced: std::cell::RefCell::new(self.announced.borrow().clone()),
            widget_notice: std::cell::RefCell::new(self.widget_notice.borrow().clone()),
        }
    }
}

impl StatusTemplateState {
    /// The state of a configured `layout`.
    pub fn new(layout: StatusBarLayout) -> Self {
        Self {
            layout,
            announced: Default::default(),
            widget_notice: Default::default(),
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
    /// unknown name, a third `{spacer}`, text with no widget before it) or names a
    /// contributed widget no enabled plugin declares (`contributed`); a name
    /// whose plugin host has not said what it runs yet is not a rejection.
    /// A rejected template gives the view's default, and the notice naming
    /// the key and the reason for [`TEMPLATE_NOTICE_DURATION`] from the
    /// first time this rejection is resolved. A contributed widget's notice
    /// ([`Self::announce_widget`]) is shown with it, for as long.
    pub fn resolve(
        &self,
        view: StatusView,
        contributed: &crate::view_model::contributed_widgets::ContributedWidgets,
        now: std::time::Instant,
    ) -> (StatusTemplate, Option<String>) {
        let (template, rejection) = self.resolve_template(view, contributed, now);
        let widget = self
            .widget_notice
            .borrow()
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < TEMPLATE_NOTICE_DURATION)
            .map(|(text, _)| text.clone());
        let notice = match (rejection, widget) {
            (Some(rejection), Some(widget)) => Some(format!("{rejection} \u{b7} {widget}")),
            (rejection, widget) => rejection.or(widget),
        };
        (template, notice)
    }

    /// Show `notice` from a contributed widget (an intent its Extension may
    /// not send, INT-AREQ7), or a workspace tool's report that it is not
    /// configured or did not open (`specs/TUI-PRD.md` TWT-AREQ2), in the
    /// relay notice's place for [`TEMPLATE_NOTICE_DURATION`] from `now`; a
    /// later notice replaces it.
    pub fn announce_widget(&self, notice: String, now: std::time::Instant) {
        *self.widget_notice.borrow_mut() = Some((notice, now));
    }

    /// [`Self::resolve`] without the widget notice.
    fn resolve_template(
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
        let notice = rejection.map(|reason| {
            let setting = format!("tui.status-bar.{key}");
            tr(&t!(
                "{$setting} rejected: {$reason}",
                ctx = "status bar template notice"
            ))
        });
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
    /// Whether the keys it shows are typed after the leader: the leader
    /// caption is shown while any such widget is (SVSB-AREQ14).
    needs_leader: bool,
    /// The priority its template entry writes (SVSB-AREQ15); `None`: the
    /// kind's default.
    priority: Option<u8>,
    /// The text its template entry writes after it (SVSB-AREQ20), drawn
    /// after it and shown only while it is. With text the row draws the
    /// widget in one form more than `forms`: row form 0 is `forms[0]` with
    /// the text, row form `n` is `forms[n - 1]` with the text shortened to
    /// [`TEXT_COMPACT`].
    text: Option<String>,
}

/// The compact form of template text (SVSB-AREQ20, § "When the row is too
/// narrow" step 1): `Ctrl+6 then` becomes `Ctrl+6 …`.
const TEXT_COMPACT: &str = "\u{2026}";

impl<K> StatusWidget<K> {
    fn built_in(kind: WidgetKind, forms: Vec<Vec<Piece<K>>>) -> Self {
        Self {
            kind,
            name: None,
            forms,
            needs_leader: false,
            priority: None,
            text: None,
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

    /// The widget with the priority its template entry writes (SVSB-AREQ15).
    pub fn with_priority(mut self, priority: Option<u8>) -> Self {
        self.priority = priority;
        self
    }

    /// The priority the widget gives up its space by: its template entry's,
    /// else its kind's default (SVSB-AREQ15).
    pub fn priority(&self) -> u8 {
        self.priority.unwrap_or_else(|| self.kind.default_priority())
    }

    /// The widget with the text its template entry writes after it
    /// (SVSB-AREQ20); `None` leaves it without.
    pub fn with_text(mut self, text: Option<&str>) -> Self {
        self.text = text.filter(|text| !text.is_empty()).map(str::to_string);
        self
    }

    /// How many forms the row may draw it in: its own, and with text one
    /// more (its widest with the text whole).
    fn form_count(&self) -> usize {
        self.forms.len() + usize::from(self.text.is_some())
    }

    /// The row form that draws the widget's own form `own` (`forms[own]`)
    /// with its text shortened: with text every own form is one further on,
    /// past the form with the text whole.
    fn row_form(&self, own: usize) -> usize {
        own + usize::from(self.text.is_some())
    }

    /// The text drawn after the widget in row form `form`: whole in form 0,
    /// [`TEXT_COMPACT`] after it; `None` without text.
    fn text_in(&self, form: usize) -> Option<&str> {
        self.text.as_deref().map(|text| if form == 0 { text } else { TEXT_COMPACT })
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
            needs_leader: false,
            priority: None,
            text: None,
        })
    }

    /// Display columns of row form `form` (the last form when past it), its
    /// text included, one space from it.
    fn width(&self, form: usize) -> usize {
        let text = self.text_in(form).map_or(0, |text| 1 + text.width());
        self.form(form).iter().map(|piece| piece.text.width()).sum::<usize>() + text
    }

    /// The pieces of row form `form` (the last form when past it), without
    /// its text.
    fn form(&self, form: usize) -> &[Piece<K>] {
        let own = if self.text.is_some() {
            form.saturating_sub(1)
        } else {
            form
        };
        let last = self.forms.len().saturating_sub(1);
        self.forms.get(own.min(last)).map_or(&[], Vec::as_slice)
    }

    /// `N halts prevented`, then `N halts`; the count in the success color once
    /// any halt was prevented, muted before. A click on it runs `hit`, which
    /// opens the halts popup (SVSB-AREQ19); `None` registers no click target.
    pub fn halts(indicators: &SessionIndicatorsViewModel, theme: &Theme, hit: Option<K>) -> Self
    where
        K: Clone,
    {
        let color = if indicators.halts_prevented > 0 {
            theme.success
        } else {
            theme.muted
        };
        let style = Style::default().fg(color);
        Self {
            kind: WidgetKind::Halts,
            name: None,
            needs_leader: false,
            priority: None,
            text: None,
            forms: vec![
                vec![Piece::new(indicators.halts_label(), style, hit.clone())],
                vec![Piece::new(indicators.halts_label_compact(), style, hit)],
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
            needs_leader: false,
            priority: None,
            text: None,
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

    /// The session cost `$12.34` (SVSB-AREQ6), `≈$12.34` when the real figure
    /// holds a plan-cost estimate, or `~$12.34` when an API-equivalent figure
    /// stands in for a real cost a request does not have; the value in the
    /// text color, the mark muted (§ Colors).
    /// A click on it opens the cost popup.
    pub fn cost(segment: &CostSegment, theme: &Theme, hit: K) -> Self
    where
        K: Clone,
    {
        Self {
            kind: WidgetKind::Cost,
            name: None,
            needs_leader: false,
            priority: None,
            text: None,
            forms: vec![marked_pieces(segment.mark, &segment.total, theme, hit)],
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
            needs_leader: false,
            priority: None,
            text: None,
            forms: vec![marked_pieces(segment.mark, &segment.rate, theme, hit)],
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
            needs_leader: false,
            priority: None,
            text: None,
        }
    }

    /// `N% ctx`, colored by [`context_color`]; a click on it opens the
    /// context breakdown (SVSB-AREQ3).
    pub fn context(percent: u8, theme: &Theme, hit: K) -> Self {
        Self {
            kind: WidgetKind::Context,
            name: None,
            needs_leader: false,
            priority: None,
            text: None,
            forms: vec![vec![Piece::new(
                tr(&t!("{$percent}% ctx", ctx = "context window usage")),
                Style::default().fg(context_color(percent, theme)),
                Some(hit),
            )]],
        }
    }

    /// The widget, its keys typed after the leader when `after_leader`: it
    /// is then one of the leader commands the caption is shown for
    /// (SVSB-AREQ14).
    pub fn after_leader(mut self, after_leader: bool) -> Self {
        self.needs_leader = after_leader;
        self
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
            needs_leader: false,
            priority: None,
            text: None,
            forms: vec![vec![Piece::new(
                label,
                Style::default().fg(theme.muted),
                None,
            )]],
        })
    }

    /// The leader key alone (`Ctrl+6`, SVSB-AREQ20) in the accent color
    /// (§ Colors); a click on it enters leader mode. The words after it are
    /// the template's text (the default templates write `then`). `None` when
    /// `key` is empty (the leader has no binding).
    pub fn leader(key: &str, theme: &Theme, hit: K) -> Option<Self> {
        let key = key.trim();
        (!key.is_empty()).then(|| {
            Self::built_in(
                WidgetKind::Leader,
                vec![vec![Piece::new(
                    key,
                    Style::default().fg(theme.accent),
                    Some(hit),
                )]],
            )
        })
    }

    /// The inbox bell with its count, `🔔 N` (SVSB-AREQ14, LRK-AREQ7); a
    /// click on it runs `hit`.
    pub fn inbox(count: usize, theme: &Theme, hit: K) -> Self
    where
        K: Clone,
    {
        Self::built_in(
            WidgetKind::Inbox,
            vec![vec![
                Piece::new(
                    "\u{1f514} ",
                    Style::default().fg(theme.text),
                    Some(hit.clone()),
                ),
                Piece::new(
                    count.to_string(),
                    Style::default().fg(theme.text),
                    Some(hit),
                ),
            ]],
        )
    }

    /// A shortcut widget (SVSB-AREQ14): `kind`'s `label` after the keys that
    /// run its command (`n New conversation`, `Alt+] Next in inbox`), the
    /// keys in the accent color and the label in the text color, all a click
    /// target running the command without the leader. A key typed after the
    /// leader (`key.after_leader`) makes the widget one of the leader
    /// commands the caption is shown for. A command with no binding shows
    /// its label alone.
    pub fn shortcut(kind: WidgetKind, key: &ShortcutKey, label: &str, theme: &Theme, hit: K) -> Self
    where
        K: Clone,
    {
        let mut pieces = Vec::with_capacity(2);
        let key_text = key.key.trim();
        if !key_text.is_empty() {
            pieces.push(Piece::new(
                format!("{key_text} "),
                Style::default().fg(theme.accent),
                Some(hit.clone()),
            ));
        }
        pieces.push(Piece::new(
            label,
            Style::default().fg(theme.text),
            Some(hit),
        ));
        Self {
            kind,
            name: None,
            forms: vec![pieces],
            needs_leader: key.after_leader && !key_text.is_empty(),
            priority: None,
            text: None,
        }
    }

    /// The `tools` widget (SVSB-AREQ13): one chip per configured workspace
    /// tool in `chips`' order, each its key (accent) and its label (text)
    /// as a shortcut widget draws them, `t Shell  g Changes  e Editor`, the
    /// chips set apart by [`TOOL_CHIP_SEPARATOR`]. Every chip is a click
    /// target `hit(tool)` over exactly its own cells; the blanks between
    /// chips are no target. A chip with no key (the post-record and replay
    /// viewers, or a key the user unbound) shows its label alone.
    ///
    /// The compact form is the keys only, `t g e` (§ "When the row is too
    /// narrow", step 5), each key still its chip's target; a keyless chip
    /// keeps its label there. A widget none of whose chips has a key has no
    /// compact form: `Shell  Changes  Editor` is its only one. A key typed
    /// after the leader makes the widget one of the leader commands the
    /// caption is shown for (SVSB-AREQ14). `None` when no tool is
    /// configured: the widget takes no space.
    pub fn tools(
        chips: &[ToolChip],
        theme: &Theme,
        hit: impl Fn(WorkspaceTool) -> K,
    ) -> Option<Self> {
        if chips.is_empty() {
            return None;
        }
        let key_style = Style::default().fg(theme.accent);
        let label_style = Style::default().fg(theme.text);
        let gap = |pieces: &mut Vec<Piece<K>>, separator: &str| {
            if !pieces.is_empty() {
                pieces.push(Piece::new(separator, label_style, None));
            }
        };
        let mut full = Vec::with_capacity(chips.len() * 3);
        let mut compact = Vec::with_capacity(chips.len() * 2);
        let mut any_key = false;
        let mut needs_leader = false;
        for chip in chips {
            let key = chip.key.key.trim();
            let label = chip.tool.label();
            gap(&mut full, TOOL_CHIP_SEPARATOR);
            gap(&mut compact, " ");
            if key.is_empty() {
                full.push(Piece::new(label, label_style, Some(hit(chip.tool))));
                compact.push(Piece::new(label, label_style, Some(hit(chip.tool))));
            } else {
                any_key = true;
                needs_leader |= chip.key.after_leader;
                full.push(Piece::new(
                    format!("{key} "),
                    key_style,
                    Some(hit(chip.tool)),
                ));
                full.push(Piece::new(label, label_style, Some(hit(chip.tool))));
                compact.push(Piece::new(key, key_style, Some(hit(chip.tool))));
            }
        }
        let mut forms = vec![full];
        if any_key {
            forms.push(compact);
        }
        Some(Self {
            kind: WidgetKind::Tools,
            name: None,
            forms,
            needs_leader,
            priority: None,
            text: None,
        })
    }

    /// The session's current model (SVSB-AREQ14) in the text color, by its
    /// name (`assets/model-names.json`: `claude-opus-4-7` is "Opus 4.7"); a
    /// click on it opens the cost popup. `None` for an empty name.
    pub fn model(model: &str, theme: &Theme, hit: K) -> Option<Self> {
        let model = crate::model_names::model_label(model);
        (!model.is_empty()).then(|| {
            Self::built_in(
                WidgetKind::Model,
                vec![vec![Piece::new(
                    model,
                    Style::default().fg(theme.text),
                    Some(hit),
                )]],
            )
        })
    }
}

/// The key a shortcut widget shows (SVSB-AREQ14): the user's binding, and
/// whether it is typed after the leader. A command behind the leader shows
/// only its post-leader key (`n`); a key that needs no leader is written
/// whole (`Alt+]`). Empty when the command has no binding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutKey {
    pub key: String,
    pub after_leader: bool,
}

impl ShortcutKey {
    /// A key that needs no leader, written whole.
    pub fn bare(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            after_leader: false,
        }
    }

    /// A key typed after the leader.
    pub fn after_leader(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            after_leader: true,
        }
    }
}

/// The literal key of the session viewer's `?` shortcut list: the help modal,
/// and in the live recorder the command palette after the leader. It has no
/// `keys:*` binding of its own (`Agent-Activity-TUI-PRD.md` § Global Help).
pub const HELP_KEY: &str = "?";

/// The labels of the global shortcut widgets, the WebUI's terms
/// (SVSB-AREQ1, SVSB-AREQ14), in the interface language.
pub fn next_label() -> String {
    tr(&t!("Next in inbox", ctx = "status bar shortcut"))
}
/// See [`next_label`].
pub fn new_label() -> String {
    tr(&t!("New conversation", ctx = "status bar shortcut"))
}
/// See [`next_label`].
pub fn help_label() -> String {
    tr(&t!("All shortcuts", ctx = "status bar shortcut"))
}

/// The blanks between two chips of the `tools` widget's full form
/// (`t Shell  g Changes  e Editor`, `specs/Session-Viewer-Status-Bar.md`
/// § Segments): the chips are one widget, so they are not set apart by `•`.
pub const TOOL_CHIP_SEPARATOR: &str = "  ";

/// One chip of the `tools` widget (SVSB-AREQ13): a configured workspace tool
/// and the key that opens it, as its shortcut widget shows it. In the live
/// recorder the key is the tool's follower, typed after the leader (`t`,
/// `g`, `e`, the user's `keys:open-workspace-*`); the post-record and replay
/// viewers, which open the tools only from their chips, give none
/// ([`ToolChip::keyless`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolChip {
    pub tool: WorkspaceTool,
    pub key: ShortcutKey,
}

impl ToolChip {
    /// The chip of `tool` with no key: its label alone.
    pub fn keyless(tool: WorkspaceTool) -> Self {
        Self {
            tool,
            key: ShortcutKey::default(),
        }
    }
}

/// What a view offers of the shortcut widgets, with the keys each shows
/// (SVSB-AREQ14), resolved from the user's bindings by the view's owner. A
/// command the view does not offer is `None` and its widget takes no space.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusShortcuts {
    /// The inbox count and `keys:inbox-next` while an inbox source is
    /// attached (LRK-AREQ7): the bell and `Next in inbox`.
    pub inbox: Option<(usize, ShortcutKey)>,
    /// New conversation (`keys:draft-new-task`).
    pub new: Option<ShortcutKey>,
    /// All shortcuts ([`HELP_KEY`]).
    pub help: Option<ShortcutKey>,
    /// The leader as the operator types it (`Ctrl+6`), in a view with a
    /// leader: the `leader` widget (SVSB-AREQ20).
    pub leader: Option<String>,
    /// The `tools` widget's chips, one per configured workspace tool
    /// (SVSB-AREQ13); empty, and the widget not shown, while none is.
    pub tools: Vec<ToolChip>,
}

impl StatusShortcuts {
    /// A view without a leader whose `?` lists every shortcut: the native
    /// post-record viewer, the Agent Activity view outside the live
    /// recorder. `new` is the key of New conversation where the view offers
    /// it.
    pub fn without_leader(new: Option<String>) -> Self {
        Self {
            inbox: None,
            new: new.map(ShortcutKey::bare),
            help: Some(ShortcutKey::bare(HELP_KEY)),
            leader: None,
            tools: Vec::new(),
        }
    }
}

/// The click targets of the shortcut widgets, in a view's own hit type.
#[derive(Debug, Clone)]
pub struct ShortcutHits<K> {
    pub inbox: K,
    pub next: K,
    pub new: K,
    pub help: K,
    pub leader: K,
    /// The target of a `tools` chip, by its tool: what the tool's key does
    /// (SVSB-AREQ13).
    pub tool: fn(WorkspaceTool) -> K,
}

/// The shortcut widgets `shortcuts` offers (the bell, Next in inbox, New
/// conversation, All shortcuts, the workspace tools' chips and the leader
/// caption), each a click target from `hits`; the template places them.
pub fn shortcut_widgets<K: Clone>(
    shortcuts: &StatusShortcuts,
    theme: &Theme,
    hits: ShortcutHits<K>,
) -> Vec<Option<StatusWidget<K>>> {
    vec![
        shortcuts
            .inbox
            .as_ref()
            .map(|(count, _)| StatusWidget::inbox(*count, theme, hits.inbox)),
        shortcuts.inbox.as_ref().map(|(_, key)| {
            StatusWidget::shortcut(WidgetKind::Next, key, &next_label(), theme, hits.next)
        }),
        shortcuts
            .new
            .as_ref()
            .map(|key| StatusWidget::shortcut(WidgetKind::New, key, &new_label(), theme, hits.new)),
        shortcuts.help.as_ref().map(|key| {
            StatusWidget::shortcut(WidgetKind::Help, key, &help_label(), theme, hits.help)
        }),
        StatusWidget::tools(&shortcuts.tools, theme, hits.tool),
        shortcuts
            .leader
            .as_deref()
            .and_then(|leader| StatusWidget::leader(leader, theme, hits.leader)),
    ]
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

/// A figure with its muted mark (`≈` or `~`, [`CostMark::text`]) before it,
/// both in the figure's hit zone.
///
/// [`CostMark::text`]: ah_llm_cost::session_cost::CostMark::text
fn marked_pieces<K: Clone>(
    mark: ah_llm_cost::session_cost::CostMark,
    value: &str,
    theme: &Theme,
    hit: K,
) -> Vec<Piece<K>> {
    let mut pieces = Vec::with_capacity(2);
    if !mark.text().is_empty() {
        pieces.push(Piece::new(
            mark.text(),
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

/// One group's widgets and the forms the plan draws them in.
type GroupSlices<'r, K> = (&'r [StatusWidget<K>], &'r [Option<usize>]);

/// A view's status row: its widgets in template order, split into the left,
/// centre and right groups at `spacers` (§ Layout): the left group is
/// `widgets[..spacers[0]]`, the centre `widgets[spacers[0]..spacers[1]]`
/// and the right `widgets[spacers[1]..]`. A template with one `{spacer}`
/// has no centre group (`spacers[0] == spacers[1]`), one without any has
/// only the left group. With the `gutter`'s blank columns at its two ends
/// (§ Gutters). Each widget gives up its space by its priority (SVSB-AREQ15,
/// § "When the row is too narrow").
#[derive(Debug, Clone)]
pub struct StatusRow<K> {
    pub gutter: Gutter,
    pub widgets: Vec<StatusWidget<K>>,
    pub spacers: [usize; 2],
}

impl<K> StatusRow<K> {
    /// A row of `left` and `right`, each in template order, with `gutter`
    /// (a column count gives the same gutter at both ends): the two-group
    /// layout of a template with one `{spacer}`. Widgets that are not shown
    /// at the moment are simply left out (`None`), taking no space and no
    /// separator.
    pub fn new(
        gutter: impl Into<Gutter>,
        left: impl IntoIterator<Item = Option<StatusWidget<K>>>,
        right: impl IntoIterator<Item = Option<StatusWidget<K>>>,
    ) -> Self {
        Self::with_groups(gutter, left, [], right)
    }

    /// A row of three groups (SVSB-AREQ14): `left` left-aligned, `centre`
    /// centred in the free room between the other two, `right`
    /// right-aligned.
    pub fn with_groups(
        gutter: impl Into<Gutter>,
        left: impl IntoIterator<Item = Option<StatusWidget<K>>>,
        centre: impl IntoIterator<Item = Option<StatusWidget<K>>>,
        right: impl IntoIterator<Item = Option<StatusWidget<K>>>,
    ) -> Self {
        let mut widgets: Vec<_> = left.into_iter().flatten().collect();
        let first = widgets.len();
        widgets.extend(centre.into_iter().flatten());
        let second = widgets.len();
        widgets.extend(right.into_iter().flatten());
        Self {
            gutter: gutter.into(),
            widgets,
            spacers: [first, second],
        }
    }

    /// The row `template` lays out from `available`, the widgets the view
    /// shows at the moment (SVSB-AREQ8, § Layout): each template entry takes
    /// the available widget it names, in the template's order; a widget the
    /// view does not supply (not shown at the moment, or meaningless in this
    /// view) takes no space and no separator, and one the template does not
    /// name is not shown. Widgets before the first `{spacer}` form the left
    /// group, those between the two the centre group, those after the last
    /// the right group; without a spacer every widget is in the left group.
    /// Each widget takes the priority its entry writes (SVSB-AREQ15) and the
    /// text written after it (SVSB-AREQ20), which is drawn with it and so is
    /// not shown when it is not.
    pub fn from_template(
        gutter: impl Into<Gutter>,
        template: &StatusTemplate,
        available: impl IntoIterator<Item = Option<StatusWidget<K>>>,
    ) -> Self {
        let mut available: Vec<Option<StatusWidget<K>>> =
            available.into_iter().filter(Option::is_some).collect();
        let mut widgets = Vec::new();
        let mut spacers = Vec::new();
        for (index, entry) in template.entries().iter().enumerate() {
            if *entry == TemplateEntry::Spacer {
                spacers.push(widgets.len());
                continue;
            }
            if let Some(widget) = available
                .iter_mut()
                .find(|widget| widget.as_ref().is_some_and(|widget| widget.is(entry)))
                .and_then(Option::take)
            {
                widgets.push(
                    widget.with_priority(template.priority(index)).with_text(template.text(index)),
                );
            }
        }
        let first = spacers.first().copied().unwrap_or(widgets.len());
        let second = spacers.get(1).copied().unwrap_or(first);
        Self {
            gutter: gutter.into(),
            spacers: [first, second],
            widgets,
        }
    }

    /// The row's three groups as `(widgets, plan)` slices.
    fn groups<'r>(&'r self, plan: &'r [Option<usize>]) -> [GroupSlices<'r, K>; 3] {
        let [first, second] = self.spacers;
        [
            (&self.widgets[..first], &plan[..first]),
            (&self.widgets[first..second], &plan[first..second]),
            (&self.widgets[second..], &plan[second..]),
        ]
    }
}

/// How far a narrowing step takes a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// To its form at this index (its last form when it has fewer).
    Form(usize),
    /// Its template text shortened to `…` (SVSB-AREQ20).
    TextCompact,
    /// Off the row.
    Dropped,
}

/// Steps 2 to 5 of § "When the row is too narrow", which shorten widgets
/// before any widget gives up its space, whatever the priorities; step 1,
/// every template text to `…`, is [`Level::TextCompact`] on each widget that
/// has text ([`narrowing_steps`]). A `Level::Form(n)` is the widget's own
/// form `n`.
const SHORTENING_STEPS: &[&[(WidgetKind, Level)]] = &[
    // 2. The switch affordance shortens to `<destination> TUI`.
    &[(WidgetKind::Switch, Level::Form(1))],
    // 3. The halts and changes labels take their compact forms.
    &[
        (WidgetKind::Halts, Level::Form(1)),
        (WidgetKind::Changes, Level::Form(1)),
    ],
    // 4. The changes segment drops its disk size.
    &[(WidgetKind::Changes, Level::Form(2))],
    // 5. The tools widget takes its compact form (keys only).
    &[(WidgetKind::Tools, Level::Form(1))],
];

/// The form each widget of a row is drawn in; `None` for a widget given up.
type Plan = Vec<Option<usize>>;

/// One narrowing step: the widgets it takes, by their index in the row, and
/// how far.
type Step = Vec<(usize, Level)>;

/// The separator drawn between two adjacent widgets of a group: one space
/// after a widget followed by template text, which reads on into the next
/// widget (SVSB-AREQ20); else two spaces beside a docked widget, `•`
/// otherwise.
fn separator<K>(left: &StatusWidget<K>, right: &StatusWidget<K>) -> &'static str {
    if left.text.is_some() {
        TEXT_SEPARATOR
    } else if left.kind.is_docked() || right.kind.is_docked() {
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
    let mut previous: Option<&StatusWidget<K>> = None;
    for (widget, form) in shown(widgets, plan) {
        if let Some(previous) = previous {
            width += separator(previous, widget).width();
        }
        width += widget.width(form);
        previous = Some(widget);
    }
    width
}

/// Display columns the row takes under `plan`: both gutters, the groups and
/// the narrowest spacer between each two groups that show something.
fn row_width<K>(row: &StatusRow<K>, plan: &[Option<usize>]) -> usize {
    let widths = row.groups(plan).map(|(widgets, plan)| group_width(widgets, plan));
    let groups = widths.iter().filter(|&&width| width > 0).count();
    usize::from(row.gutter.left)
        + widths.iter().sum::<usize>()
        + MIN_SPACER * groups.saturating_sub(1)
        + usize::from(row.gutter.right)
}

/// The steps that shorten the contributed widgets at `indices` (step 6):
/// each takes its shorter forms one at a time, the rightmost first.
fn shortening_steps_of<K>(row: &StatusRow<K>, indices: &[usize]) -> Vec<Step> {
    let mut steps = Vec::new();
    for &index in indices.iter().rev() {
        // Own forms: the text, if any, was shortened at step 1.
        for form in 1..row.widgets[index].forms.len() {
            steps.push(vec![(index, Level::Form(form))]);
        }
    }
    steps
}

/// The narrowing steps of `row`, in order (§ "When the row is too narrow",
/// SVSB-AREQ15): the shortening steps 1 to 5 and the contributed widgets'
/// shorter forms (step 6), the rightmost first; then whole widgets (step 7)
/// by ascending priority ([`StatusWidget::priority`]: its template entry's,
/// else its default), the rightmost first of equal priorities.
///
/// The leader caption is not dropped by its priority while a leader command
/// is shown: [`narrow`] drops it with the last of them.
fn narrowing_steps<K>(row: &StatusRow<K>) -> Vec<Step> {
    let count = row.widgets.len();
    // 1. Every template text shortens to `…` (SVSB-AREQ20).
    let texts: Step = (0..count)
        .filter(|&index| row.widgets[index].text.is_some())
        .map(|index| (index, Level::TextCompact))
        .collect();
    let mut steps: Vec<Step> = std::iter::once(texts)
        .chain(SHORTENING_STEPS.iter().map(|step| {
            step.iter()
                .flat_map(|&(kind, level)| {
                    (0..count)
                        .filter(move |&index| row.widgets[index].kind == kind)
                        .map(move |index| (index, level))
                })
                .collect()
        }))
        .collect();
    let contributed: Vec<usize> = (0..count)
        .filter(|&index| row.widgets[index].kind == WidgetKind::Contributed)
        .collect();
    steps.extend(shortening_steps_of(row, &contributed));

    // A leader caption shown for leader commands drops with the last of
    // them, not by its priority.
    let has_leader_commands = row.widgets.iter().any(|widget| widget.needs_leader);
    let mut order: Vec<usize> = (0..count)
        .filter(|&index| !(has_leader_commands && row.widgets[index].kind == WidgetKind::Leader))
        .collect();
    // Ascending priority; of equal priorities the rightmost (the higher
    // index) first.
    order.sort_by_key(|&index| (row.widgets[index].priority(), std::cmp::Reverse(index)));
    steps.extend(order.into_iter().map(|index| vec![(index, Level::Dropped)]));
    steps.retain(|step| !step.is_empty());
    steps
}

/// Apply one narrowing step to `plan`.
fn narrow<K>(row: &StatusRow<K>, plan: &mut Plan, step: &[(usize, Level)]) {
    for &(index, level) in step {
        let widget = &row.widgets[index];
        let form = &mut plan[index];
        let last = widget.form_count().saturating_sub(1);
        *form = match (level, *form) {
            (_, None) | (Level::Dropped, _) => None,
            // A step never widens a widget an earlier step narrowed.
            (Level::Form(own), Some(current)) => Some(current.max(widget.row_form(own).min(last))),
            (Level::TextCompact, Some(current)) => Some(current.max(1.min(last))),
        };
    }
    // The leader caption is shown while any leader command is: once the
    // last of them is given up, so is the caption (SVSB-AREQ14).
    let had_leader_commands = row.widgets.iter().any(|widget| widget.needs_leader);
    let shows_leader_command = row
        .widgets
        .iter()
        .zip(plan.iter())
        .any(|(widget, form)| widget.needs_leader && form.is_some());
    if had_leader_commands && !shows_leader_command {
        for (widget, form) in row.widgets.iter().zip(plan.iter_mut()) {
            if widget.kind == WidgetKind::Leader {
                *form = None;
            }
        }
    }
}

/// The widest plan for `row` that fits `width` columns: every widget in its
/// widest form, then each narrowing step in turn ([`narrowing_steps`]). A
/// row too narrow for anything shows nothing.
fn plan_row<K>(row: &StatusRow<K>, width: usize) -> Plan {
    let mut plan: Plan = vec![Some(0); row.widgets.len()];
    if row_width(row, &plan) <= width {
        return plan;
    }
    for step in narrowing_steps(row) {
        narrow(row, &mut plan, &step);
        if row_width(row, &plan) <= width {
            return plan;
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
    let mut previous: Option<&StatusWidget<K>> = None;
    for (widget, form) in shown(widgets, plan) {
        if let Some(previous) = previous {
            let sep = separator(previous, widget);
            spans.push(Span::styled(sep, Style::default().fg(theme.border)));
            x = x.saturating_add(columns(sep));
        }
        let pieces = widget.form(form);
        for piece in pieces {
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
        // The template's text after the widget (SVSB-AREQ20), muted, one
        // space on; a click on it does what a click on the end of its widget
        // does (on the leader's `then`, leader mode).
        if let Some(text) = widget.text_in(form) {
            spans.push(Span::raw(" "));
            x = x.saturating_add(1);
            let width = columns(text);
            if let Some(hit) = pieces.last().and_then(|piece| piece.hit.as_ref()) {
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
            spans.push(Span::styled(
                text.to_string(),
                Style::default().fg(theme.muted),
            ));
            x = x.saturating_add(width);
        }
        previous = Some(widget);
    }
}

fn columns(text: &str) -> u16 {
    u16::try_from(text.width()).unwrap_or(u16::MAX)
}

/// Where the centre group of `centre` columns starts, as an offset into a
/// row of `width` columns whose left group ends at `left_end` and whose
/// right group starts at `right_start` (both offsets, gutters included):
/// centred in the free room between them, at least [`MIN_SPACER`] columns
/// from a group that shows something (§ Layout, SVSB-AREQ14).
fn centre_start(
    left_end: usize,
    left_shown: bool,
    right_start: usize,
    right_shown: bool,
    centre: usize,
) -> usize {
    let free = right_start.saturating_sub(left_end);
    let ideal = left_end + free.saturating_sub(centre) / 2;
    let lowest = left_end + if left_shown { MIN_SPACER } else { 0 };
    let highest =
        right_start
            .saturating_sub(centre)
            .saturating_sub(if right_shown { MIN_SPACER } else { 0 });
    ideal.min(highest).max(lowest)
}

/// Render `row` into `area` (one row): the left group after the left gutter,
/// the right group right-aligned before the right gutter and the centre
/// group centred in the free room between them (§ Layout), each widget in
/// the widest form that lets the row fit (see [`plan_row`]). Every label is
/// drawn whole or not at all.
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
    let [
        (left, left_plan),
        (centre, centre_plan),
        (right, right_plan),
    ] = row.groups(&plan);
    let left_width = group_width(left, left_plan);
    let centre_width = group_width(centre, centre_plan);
    let right_width = group_width(right, right_plan);
    let (gutter_left, gutter_right) = (usize::from(row.gutter.left), usize::from(row.gutter.right));

    let mut spans = Vec::new();
    let mut hits = Vec::new();
    // `plan_row` guarantees the groups fit beside both gutters; on a row too
    // narrow for the gutters themselves nothing is shown and it stays blank.
    if left_width + centre_width + right_width > 0 {
        let offset =
            |columns: usize| area.x.saturating_add(u16::try_from(columns).unwrap_or(u16::MAX));
        let left_end = gutter_left + left_width;
        let right_start = width.saturating_sub(gutter_right + right_width);
        spans.push(Span::raw(" ".repeat(gutter_left)));
        push_group(
            &mut spans,
            &mut hits,
            left,
            left_plan,
            offset(gutter_left),
            area.y,
            theme,
        );
        let mut at = left_end;
        if centre_width > 0 {
            let start = centre_start(
                left_end,
                left_width > 0,
                right_start,
                right_width > 0,
                centre_width,
            );
            spans.push(Span::raw(" ".repeat(start - at)));
            push_group(
                &mut spans,
                &mut hits,
                centre,
                centre_plan,
                offset(start),
                area.y,
                theme,
            );
            at = start + centre_width;
        }
        spans.push(Span::raw(" ".repeat(right_start.saturating_sub(at))));
        push_group(
            &mut spans,
            &mut hits,
            right,
            right_plan,
            offset(right_start),
            area.y,
            theme,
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
        spacers: [widgets.len(); 2],
        widgets,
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
    //! narrow", SVSB-AREQ14). Each test draws the row alone into a one-row
    //! `TestBackend`; the views' own rows are covered by
    //! `tests/status_row_layout.rs`.

    use super::*;
    use crate::view_model::session_indicators::FsSnapshotMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const MIB: u64 = 1024 * 1024;
    /// The caption of these rows: the leader with the text `then key`, as
    /// a template that keeps the wording of before SVSB-AREQ20 writes it
    /// (`{leader} then key`); [`with_caption_text`] gives a row built
    /// without a template the same text.
    const CAPTION: &str = "Ctrl+6 then key";
    const CAPTION_SHORT: &str = "Ctrl+6 \u{2026}";
    const CAPTION_TEXT: &str = "then key";

    /// The leader widget with the caption's text (SVSB-AREQ20).
    fn with_caption_text(
        leader: Option<StatusWidget<&'static str>>,
    ) -> Option<StatusWidget<&'static str>> {
        leader.map(|widget| widget.with_text(Some(CAPTION_TEXT)))
    }

    fn caption_leader(theme: &Theme) -> Option<StatusWidget<&'static str>> {
        with_caption_text(StatusWidget::leader("Ctrl+6", theme, "leader"))
    }
    const SWITCH: &str = "F4 Switch to AH TUI";
    const SWITCH_SHORT: &str = "AH TUI";
    const BELL: &str = "\u{1f514} 3";
    const NEXT: &str = "Alt+] Next in inbox";
    const NEW: &str = "n New conversation";
    const HELP: &str = "? All shortcuts";

    /// 3 halts, 5 changes / 412 MB.
    fn indicators(snapshots: FsSnapshotMode) -> SessionIndicatorsViewModel {
        SessionIndicatorsViewModel::derive(3, 5, 412 * MIB, snapshots)
    }

    /// The live recorder's shortcut widgets: the bell and Next in inbox
    /// (when `inbox`), `n New conversation` and `? All shortcuts` behind the
    /// leader, and the leader caption.
    fn shortcuts(inbox: bool) -> StatusShortcuts {
        StatusShortcuts {
            inbox: inbox.then(|| (3, ShortcutKey::bare("Alt+]"))),
            new: Some(ShortcutKey::after_leader("n")),
            help: Some(ShortcutKey::after_leader("?")),
            leader: Some("Ctrl+6".to_string()),
            tools: Vec::new(),
        }
    }

    /// A tool chip's hit name in these tests.
    fn tool_hit(tool: WorkspaceTool) -> &'static str {
        match tool {
            WorkspaceTool::Terminal => "tool:terminal",
            WorkspaceTool::Changes => "tool:changes",
            WorkspaceTool::Editor => "tool:editor",
        }
    }

    fn hits() -> ShortcutHits<&'static str> {
        ShortcutHits {
            inbox: "inbox",
            next: "next",
            new: "new",
            help: "help",
            leader: "leader",
            tool: tool_hit,
        }
    }

    /// A row of three groups: the shortcut widgets left (the caption right),
    /// the halts, the changes and `45% ctx` centred, the switch affordance
    /// and the caption right.
    fn full_row(inset: u16, inbox: bool, snapshots: FsSnapshotMode) -> StatusRow<&'static str> {
        let theme = Theme::default();
        let vm = indicators(snapshots);
        let mut shortcut = shortcut_widgets(&shortcuts(inbox), &theme, hits());
        let leader = with_caption_text(shortcut.pop().flatten());
        StatusRow::with_groups(
            inset,
            shortcut,
            [
                Some(StatusWidget::halts(&vm, &theme, None)),
                StatusWidget::changes(&vm, &theme),
                Some(StatusWidget::context(45, &theme, "context")),
            ],
            [
                StatusWidget::switch(SWITCH, SWITCH_SHORT, &theme, "switch"),
                leader,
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

    /// The cells of `rect`, a wide glyph's trailing cell (empty) skipped.
    fn text_at(cells: &[String], rect: Rect) -> String {
        cells[rect.x as usize..(rect.x + rect.width) as usize].concat()
    }

    /// Every word the row may legitimately show. A word that is not in this
    /// set is a label cut mid-way (e.g. `recor`, `Cont`, `halt`).
    fn vocabulary() -> Vec<String> {
        let vm = indicators(FsSnapshotMode::Enabled);
        let all = format!(
            "{} {} 45% ctx {SWITCH} {CAPTION} {CAPTION_SHORT} \u{2022} {BELL} {NEXT} {NEW} {HELP}",
            vm.halts_label(),
            vm.changes_label(),
        );
        all.split_whitespace().map(str::to_string).collect()
    }

    /// The narrowest width at which `needle` is still on `row`, plus one: the
    /// first width (from the widest down) at which it is gone.
    fn gone_below(row: &StatusRow<&'static str>, needle: &str) -> u16 {
        (1..=240u16)
            .rev()
            .find(|&width| !words(&render(width, row).0).contains(needle))
            .expect("dropped at some width")
    }

    /// At every width from 1 to 240 columns, for both gutters, with and
    /// without the inbox and snapshots: no word is cut, the gutters stay
    /// blank, and every hit zone covers exactly its piece's text.
    #[test]
    fn status_row_never_cuts_a_word_and_keeps_its_gutters() {
        let vocab = vocabulary();
        for inset in [1u16, 2] {
            for inbox in [false, true] {
                for snapshots in [FsSnapshotMode::Enabled, FsSnapshotMode::Disabled] {
                    let row = full_row(inset, inbox, snapshots);
                    for width in 1..=240u16 {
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
                                "leader" => &["Ctrl+6", "then key", "\u{2026}"],
                                // The bell's second cell is blank.
                                "inbox" => &["\u{1f514}  ", "3"],
                                "next" => &["Alt+] ", "Next in inbox"],
                                "new" => &["n ", "New conversation"],
                                "help" => &["? ", "All shortcuts"],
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

    /// M16 (SVSB-AREQ14, SVSB-AREQ15): each default template parses, has one
    /// spacer, names no runway, and writes for every widget exactly the
    /// default priority of § "When the row is too narrow", so the text and
    /// the table cannot drift apart.
    #[test]
    fn the_default_templates_write_the_default_priorities() {
        use ah_config_types::status_bar_template::{default_priority, parse_prioritized_template};
        for view in [
            StatusView::NativeLive,
            StatusView::PostRecord,
            StatusView::Activity,
        ] {
            let items = parse_prioritized_template(view.default_template_text())
                .expect("the default templates parse");
            let spacers = items.iter().filter(|item| item.entry == TemplateEntry::Spacer).count();
            assert_eq!(spacers, 1, "{view:?}");
            assert_eq!(items[0].entry, TemplateEntry::BuiltIn("leader"), "{view:?}");
            for item in items.iter().filter(|item| item.entry != TemplateEntry::Spacer) {
                let name = item.entry.name();
                assert_ne!(name, "runway", "{view:?}");
                assert_eq!(item.priority, default_priority(name), "{view:?}: {name}");
            }
        }
    }

    /// The narrowing order of § "When the row is too narrow" (SVSB-AREQ15):
    /// the labels shorten first (the caption to `Ctrl+6 …`, the switch
    /// affordance to `AH TUI`, the halts and changes to their compact forms,
    /// the changes without their size); then whole widgets drop by their
    /// default priorities: New conversation (20; the caption is not dropped
    /// by its priority while a leader command is shown), the switch
    /// affordance (35), All shortcuts (40) and with it the caption, the last
    /// leader command gone; then the indicators (the changes, the halts,
    /// `N% ctx`); and the inbox widgets last of all, Next in inbox (90), then
    /// the bell (95).
    #[test]
    fn status_row_narrows_in_the_specified_order() {
        let row = full_row(1, true, FsSnapshotMode::Enabled);
        let order = [
            gone_below(&row, CAPTION),
            gone_below(&row, SWITCH),
            gone_below(&row, "halts prevented"),
            gone_below(&row, "\u{00B7} 412 MB"),
            gone_below(&row, "New conversation"),
            gone_below(&row, "AH TUI"),
            gone_below(&row, "All shortcuts"),
            gone_below(&row, "changes"),
            gone_below(&row, "halts"),
            gone_below(&row, "45% ctx"),
            gone_below(&row, "Next in inbox"),
            gone_below(&row, "\u{1f514}"),
        ];
        assert!(order.windows(2).all(|pair| pair[0] > pair[1]), "{order:?}");
        // The caption goes with All shortcuts, the last leader command.
        assert_eq!(
            gone_below(&row, "Ctrl+6"),
            gone_below(&row, "All shortcuts")
        );
        // Exact rows at a few widths.
        let cases: &[(u16, String)] = &[
            (
                200,
                format!(
                    "{BELL} \u{2022} {NEXT} \u{2022} {NEW} \u{2022} {HELP} 3 halts prevented \u{2022} \
                     5 changes recorded \u{00B7} 412 MB \u{2022} 45% ctx {SWITCH} {CAPTION}"
                ),
            ),
            (
                160,
                format!(
                    "{BELL} \u{2022} {NEXT} \u{2022} {NEW} \u{2022} {HELP} 3 halts prevented \u{2022} \
                     5 changes recorded \u{00B7} 412 MB \u{2022} 45% ctx {SWITCH} {CAPTION_SHORT}"
                ),
            ),
            (
                120,
                format!(
                    "{BELL} \u{2022} {NEXT} \u{2022} {NEW} \u{2022} {HELP} 3 halts \u{2022} \
                     5 changes \u{2022} 45% ctx {SWITCH_SHORT} {CAPTION_SHORT}"
                ),
            ),
            (
                80,
                format!("{BELL} \u{2022} {NEXT} 3 halts \u{2022} 5 changes \u{2022} 45% ctx"),
            ),
            (30, format!("{BELL} \u{2022} {NEXT}")),
            (6, BELL.to_string()),
            (4, String::new()),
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
        for width in 1..=240u16 {
            let (cells, _) = render(width, &row);
            let text = text(&cells);
            assert!(!text.contains("changes"), "width {width}: {text:?}");
        }
        let (cells, _) = render(140, &row);
        assert_eq!(
            words(&cells),
            format!("{NEW} \u{2022} {HELP} 3 halts prevented \u{2022} 45% ctx {SWITCH} {CAPTION}")
        );
    }

    /// The groups' exact geometry (§ Layout): the left group starts after
    /// the gutter, the last docked widget ends before the gutter, the centre
    /// group's midpoint is the free room's midpoint within one column, and
    /// widgets of a group are separated by ` • `, docked ones by two spaces.
    #[test]
    fn status_row_places_three_groups_exactly() {
        for inset in [1u16, 2] {
            for width in [200u16, 240] {
                let row = full_row(inset, true, FsSnapshotMode::Enabled);
                let (cells, _) = render(width, &row);
                let pad = " ".repeat(usize::from(inset));
                let left = format!("{pad}{BELL} \u{2022} {NEXT} \u{2022} {NEW} \u{2022} {HELP}");
                let centre = "3 halts prevented \u{2022} 5 changes recorded \u{00B7} 412 MB \u{2022} 45% ctx";
                let right = format!("{SWITCH}  {CAPTION}{pad}");
                let free = usize::from(width) - left.width() - right.width();
                let before = (free - centre.width()) / 2;
                let after = free - centre.width() - before;
                // One symbol per cell: the bell's second cell is a blank.
                assert_eq!(
                    text(&cells),
                    format!(
                        "{}{}{centre}{}{right}",
                        left.replace('\u{1f514}', "\u{1f514} "),
                        " ".repeat(before),
                        " ".repeat(after)
                    ),
                    "inset {inset}, width {width}"
                );
                assert!(before.abs_diff(after) <= 1);
            }
        }
    }

    /// A template with one spacer keeps the two-group layout; one with two
    /// spacers but an empty left group centres the indicators in the room
    /// left of the right group.
    #[test]
    fn one_spacer_keeps_two_groups_and_an_empty_group_takes_no_room() {
        let theme = Theme::default();
        let template =
            StatusTemplate::parse("{context} {spacer} {leader} then key").expect("parses");
        let row = StatusRow::from_template(
            1,
            &template,
            [
                Some(StatusWidget::context(45, &theme, "context")),
                StatusWidget::leader("Ctrl+6", &theme, "leader"),
            ],
        );
        let (cells, _) = render(60, &row);
        assert_eq!(
            text(&cells),
            format!(
                " 45% ctx{}{CAPTION} ",
                " ".repeat(60 - 2 - 7 - CAPTION.width())
            )
        );
        let template =
            StatusTemplate::parse("{help} {spacer} {context} {spacer} {leader} then key")
                .expect("parses");
        let row = StatusRow::from_template(
            0,
            &template,
            [
                Some(StatusWidget::context(45, &theme, "context")),
                StatusWidget::leader("Ctrl+6", &theme, "leader"),
            ],
        );
        let (cells, _) = render(60, &row);
        let free = 60 - CAPTION.width();
        let before = (free - 7) / 2;
        assert_eq!(
            text(&cells),
            format!(
                "{}45% ctx{}{CAPTION}",
                " ".repeat(before),
                " ".repeat(free - 7 - before)
            )
        );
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
            let (cells, _) = render(200, &row);
            let text = text(&cells);
            let first = cells.iter().position(|c| c != " ").expect("drawn");
            let last = cells.iter().rposition(|c| c != " ").expect("drawn");
            assert_eq!(first, usize::from(left), "{text}");
            assert_eq!(last, 200 - 1 - usize::from(right), "{text}");
            assert!(text.trim_end().ends_with(CAPTION), "{text}");
        }
        // The narrowing counts both gutters: the full row needs exactly its
        // groups, the narrowest spacers and the two gutters.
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
                Some(StatusWidget::halts(&vm, &theme, None)),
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

    /// The native live recorder's default template's indicators with the
    /// model and the cost segments (`{model} {cost} {cost-rate} {context}
    /// {halts} {changes}`: the WebUI's order) in the centre, `? All
    /// shortcuts` behind the leader on the left and the caption on the right,
    /// Claude Code's gutter of 2.
    fn cost_row(mark: ah_llm_cost::session_cost::CostMark) -> StatusRow<&'static str> {
        let theme = Theme::default();
        let vm = indicators(FsSnapshotMode::Enabled);
        let segment = CostSegment {
            mark,
            total: "$3.12".to_string(),
            rate: "$4.20/h".to_string(),
        };
        StatusRow::with_groups(
            2,
            [Some(StatusWidget::shortcut(
                WidgetKind::Help,
                &ShortcutKey::after_leader("?"),
                &help_label(),
                &theme,
                "help",
            ))],
            [
                StatusWidget::model("claude-opus-4-7", &theme, "cost"),
                Some(StatusWidget::cost(&segment, &theme, "cost")),
                Some(StatusWidget::cost_rate(&segment, &theme, "cost")),
                Some(StatusWidget::context(45, &theme, "context")),
                Some(StatusWidget::halts(&vm, &theme, None)),
                StatusWidget::changes(&vm, &theme),
            ],
            [caption_leader(&theme)],
        )
    }

    /// SVSB-AREQ6, SVSB-AREQ10, SVSB-AREQ14: the model, the cost and the
    /// spending rate lead the indicators, then `N% ctx`, the halts and the
    /// changes (the WebUI's order), separated by `•`. Narrowing, the labels
    /// shorten, All shortcuts (40) drops with the caption, then the
    /// indicators by their default priorities: the spending rate, the
    /// changes, the halts, the model, the cost and `N% ctx` last.
    #[test]
    fn the_cost_segments_render_and_drop_in_their_order() {
        let row = cost_row(ah_llm_cost::session_cost::CostMark::None);
        let full = "Opus 4.7 \u{2022} $3.12 \u{2022} $4.20/h \u{2022} 45% ctx \u{2022} 3 halts prevented \
                    \u{2022} 5 changes recorded \u{00B7} 412 MB";
        let (cells, hits) = render(202, &row);
        assert_eq!(words(&cells), format!("{HELP} {full} {CAPTION}"));
        // The model and both cost segments are the cost popup's click
        // targets, exactly their cells.
        let zones: Vec<String> = hits
            .iter()
            .filter(|(hit, _)| *hit == "cost")
            .map(|(_, rect)| text_at(&cells, *rect))
            .collect();
        assert_eq!(zones, ["Opus 4.7", "$3.12", "$4.20/h"]);
        let order = [
            gone_below(&row, "All shortcuts"),
            gone_below(&row, "$4.20/h"),
            gone_below(&row, "changes"),
            gone_below(&row, "halts"),
            gone_below(&row, "Opus 4.7"),
            gone_below(&row, "$3.12"),
            gone_below(&row, "45% ctx"),
        ];
        assert!(order.windows(2).all(|pair| pair[0] > pair[1]), "{order:?}");
        assert_eq!(
            gone_below(&row, "Ctrl+6"),
            gone_below(&row, "All shortcuts")
        );
    }

    /// § Segments, § Colors: an approximate figure reads `~$3.12` and
    /// `~$4.20/h`, the `~` muted and inside the hit zone.
    #[test]
    fn an_approximate_cost_has_a_muted_tilde() {
        let row = cost_row(ah_llm_cost::session_cost::CostMark::Approximate);
        let mut terminal = Terminal::new(TestBackend::new(202, 1)).expect("terminal");
        let mut hits = Vec::new();
        terminal
            .draw(|f| hits = render_status_row(f, f.area(), &Theme::default(), &row))
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> = (0..202).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        let text = text(&cells);
        assert!(text.contains("~$3.12 \u{2022} ~$4.20/h"), "{text}");
        let tilde = cells.iter().position(|c| c == "~").expect("tilde") as u16;
        assert_eq!(buffer[(tilde, 0)].fg, Theme::default().muted);
        assert_eq!(buffer[(tilde + 1, 0)].fg, Theme::default().text);
        let zones: Vec<String> = hits
            .iter()
            .filter(|(hit, _)| *hit == "cost")
            .map(|(_, rect)| text_at(&cells, *rect))
            .collect();
        assert_eq!(zones, ["Opus 4.7", "~", "$3.12", "~", "$4.20/h"]);
    }

    /// § Segments, § Colors: a real figure that holds a plan-cost estimate
    /// reads `≈$3.12` and `≈$4.20/h`, the `≈` muted and inside the hit zone.
    #[test]
    fn a_plan_estimate_cost_has_a_muted_almost_equal_sign() {
        let row = cost_row(ah_llm_cost::session_cost::CostMark::PlanEstimate);
        let mut terminal = Terminal::new(TestBackend::new(202, 1)).expect("terminal");
        let mut hits = Vec::new();
        terminal
            .draw(|f| hits = render_status_row(f, f.area(), &Theme::default(), &row))
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> = (0..202).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        let text = text(&cells);
        assert!(
            text.contains("\u{2248}$3.12 \u{2022} \u{2248}$4.20/h"),
            "{text}"
        );
        assert!(!text.contains('~'), "{text}");
        let mark = cells.iter().position(|c| c == "\u{2248}").expect("mark") as u16;
        assert_eq!(buffer[(mark, 0)].fg, Theme::default().muted);
        assert_eq!(buffer[(mark + 1, 0)].fg, Theme::default().text);
        let zones: Vec<String> = hits
            .iter()
            .filter(|(hit, _)| *hit == "cost")
            .map(|(_, rect)| text_at(&cells, *rect))
            .collect();
        assert_eq!(
            zones,
            ["Opus 4.7", "\u{2248}", "$3.12", "\u{2248}", "$4.20/h"]
        );
    }

    /// § Colors: a shortcut's keys are accented and its label in the text
    /// color; the caption is muted with the leader accented.
    #[test]
    fn shortcut_keys_are_accented() {
        let row = full_row(1, true, FsSnapshotMode::Enabled);
        let mut terminal = Terminal::new(TestBackend::new(200, 1)).expect("terminal");
        terminal
            .draw(|f| {
                render_status_row(f, f.area(), &Theme::default(), &row);
            })
            .expect("render");
        let buffer = terminal.backend().buffer();
        let cells: Vec<String> = (0..200).map(|x| buffer[(x, 0)].symbol().to_string()).collect();
        let theme = Theme::default();
        let at = |needle: &str| -> u16 {
            let text = cells.concat();
            let byte = text.find(needle).expect(needle);
            // Display column of the byte offset: one cell per symbol.
            let mut column = 0;
            let mut seen = 0;
            for cell in &cells {
                if seen >= byte {
                    break;
                }
                seen += cell.len();
                column += 1;
            }
            column
        };
        assert_eq!(buffer[(at("Alt+]"), 0)].fg, theme.accent);
        assert_eq!(buffer[(at("Next in inbox"), 0)].fg, theme.text);
        assert_eq!(buffer[(at("n New"), 0)].fg, theme.accent);
        assert_eq!(buffer[(at("Ctrl+6"), 0)].fg, theme.accent);
        assert_eq!(buffer[(at("then key"), 0)].fg, theme.muted);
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

    // ── The `tools` widget (SVSB-AREQ13) ──

    /// The live recorder's chips of `tools`, by their default followers
    /// after the leader.
    fn live_chips(tools: &[WorkspaceTool]) -> Vec<ToolChip> {
        tools
            .iter()
            .map(|&tool| ToolChip {
                tool,
                key: ShortcutKey::after_leader(match tool {
                    WorkspaceTool::Terminal => "t",
                    WorkspaceTool::Changes => "g",
                    WorkspaceTool::Editor => "e",
                }),
            })
            .collect()
    }

    /// A row of `tools`' widget alone, right-aligned after a spacer, with the
    /// leader caption docked after it.
    fn tools_row(chips: &[ToolChip]) -> StatusRow<&'static str> {
        let theme = Theme::default();
        let shortcuts = StatusShortcuts {
            leader: Some("Ctrl+6".to_string()),
            tools: chips.to_vec(),
            ..StatusShortcuts::default()
        };
        let mut widgets = shortcut_widgets(&shortcuts, &theme, hits());
        let leader = with_caption_text(widgets.pop().flatten());
        let tools = widgets.pop().flatten();
        StatusRow::new(1, [], [tools, leader])
    }

    /// No configured tool, no widget: it takes no space and no separator,
    /// and the caption it would be shown for is not shown for it.
    #[test]
    fn the_tools_widget_with_no_tool_configured_takes_no_space() {
        let theme = Theme::default();
        assert!(StatusWidget::tools(&[], &theme, tool_hit).is_none());
        let (cells, hits) = render(40, &tools_row(&[]));
        assert_eq!(text(&cells).trim(), CAPTION, "{:?}", text(&cells));
        assert!(hits.iter().all(|(hit, _)| *hit == "leader"), "{hits:?}");
    }

    /// The full form lists the configured tools only, in the order given,
    /// each its key then its label; every chip is a hit zone over exactly
    /// its own cells, and the blanks between chips are none.
    #[test]
    fn the_tools_widget_lists_each_chip_with_its_own_hit_zone() {
        let chips = live_chips(&[WorkspaceTool::Terminal, WorkspaceTool::Editor]);
        let (cells, hits) = render(60, &tools_row(&chips));
        let row = text(&cells);
        assert!(
            row.ends_with(&format!("t Shell  e Editor  {CAPTION} ")),
            "{row:?}"
        );
        assert!(!row.contains("Changes"), "{row:?}");
        let zones: Vec<(&str, String)> = hits
            .iter()
            .filter(|(hit, _)| hit.starts_with("tool:"))
            .map(|(hit, rect)| (*hit, text_at(&cells, *rect)))
            .collect();
        assert_eq!(
            zones,
            [
                ("tool:terminal", "t ".to_string()),
                ("tool:terminal", "Shell".to_string()),
                ("tool:editor", "e ".to_string()),
                ("tool:editor", "Editor".to_string()),
            ]
        );
        // The two blanks between `Shell` and `e` belong to no zone.
        let shell = hits.iter().find(|(_, rect)| text_at(&cells, *rect) == "Shell").unwrap().1;
        for x in shell.x + shell.width..shell.x + shell.width + 2 {
            assert!(
                hits.iter().all(|(_, rect)| x < rect.x || x >= rect.x + rect.width),
                "column {x} is a target"
            );
        }
    }

    /// Too narrow for the chips, the widget takes its compact form, the keys
    /// only (`t g e`, step 5), each key still its chip's target, before it is
    /// given up; it is one of the leader commands, so the caption drops with
    /// it.
    #[test]
    fn the_tools_widget_compacts_to_its_keys_then_drops_with_the_caption() {
        let chips = live_chips(&WorkspaceTool::ALL);
        let row = tools_row(&chips);
        let full = format!("t Shell  g Changes  e Editor  {CAPTION_SHORT}");
        let compact = format!("t g e  {CAPTION_SHORT}");
        // Wide enough for the full form with the short caption, then one
        // column less.
        let width = u16::try_from(full.width() + 2).unwrap();
        let (cells, _) = render(width, &row);
        assert_eq!(text(&cells).trim(), full);
        let (cells, hits) = render(width - 1, &row);
        assert_eq!(text(&cells).trim(), compact);
        let keys: Vec<(&str, String)> = hits
            .iter()
            .filter(|(hit, _)| hit.starts_with("tool:"))
            .map(|(hit, rect)| (*hit, text_at(&cells, *rect)))
            .collect();
        assert_eq!(
            keys,
            [
                ("tool:terminal", "t".to_string()),
                ("tool:changes", "g".to_string()),
                ("tool:editor", "e".to_string()),
            ]
        );
        // One column short of the compact form: nothing is left, the caption
        // having gone with the last leader command.
        let narrowest = u16::try_from(compact.width() + 2).unwrap();
        let (cells, _) = render(narrowest, &row);
        assert_eq!(text(&cells).trim(), compact);
        let (cells, _) = render(narrowest - 1, &row);
        assert_eq!(text(&cells).trim(), "", "{:?}", text(&cells));
    }

    /// Keyless chips (the post-record and replay viewers) show their labels
    /// alone and have no compact form; they are no leader commands, so no
    /// caption is shown for them. A chip whose key the user unbound keeps
    /// its label in the compact form.
    #[test]
    fn keyless_chips_show_their_labels_and_have_one_form() {
        let theme = Theme::default();
        let keyless: Vec<ToolChip> =
            WorkspaceTool::ALL.into_iter().map(ToolChip::keyless).collect();
        let widget = StatusWidget::tools(&keyless, &theme, tool_hit).expect("a widget");
        assert_eq!(widget.forms.len(), 1, "one form");
        assert!(!widget.needs_leader);
        let row = StatusRow::new(1, [], [Some(widget)]);
        let (cells, _) = render(40, &row);
        assert_eq!(text(&cells).trim(), "Shell  Changes  Editor");

        let mut mixed = live_chips(&[WorkspaceTool::Terminal, WorkspaceTool::Editor]);
        mixed[1].key = ShortcutKey::after_leader("");
        let widget = StatusWidget::tools(&mixed, &theme, tool_hit).expect("a widget");
        assert!(widget.needs_leader, "`t` is typed after the leader");
        let row = StatusRow::new(1, [], [Some(widget)]);
        let wide = "t Shell  Editor";
        let (cells, _) = render(u16::try_from(wide.width() + 2).unwrap(), &row);
        assert_eq!(text(&cells).trim(), wide);
        let (cells, _) = render(u16::try_from(wide.width() + 1).unwrap(), &row);
        assert_eq!(text(&cells).trim(), "t Editor");
    }
}
