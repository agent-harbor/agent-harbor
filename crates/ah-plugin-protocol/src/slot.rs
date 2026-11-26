// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `slot` extension-point host model (X3, OSS tier).
//!
//! A slot is a **tiny typed widget/frame** in a host-managed inline location — the
//! status bar, a task-card badge, or an indicator. Unlike a `panel` (which owns a
//! large box and free-renders), the host owns placement *and* a hard size limit
//! per location, so a slot can never disturb the surrounding layout. The plugin
//! supplies a small frame for either surface (web HTML / TUI ANSI); the host
//! **clamps** it to the location's max size and **sanitizes** its content.

use crate::messages::{BoxSize, PluginManifest, SlotFrameParams, SlotUpsertParams};
use crate::sanitize::{clamp_display_width, sanitize_item_text, sanitize_terminal_text};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// The host-managed inline locations a slot may target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotLocation {
    /// A cell in the status bar (one row, narrow).
    StatusBar,
    /// A badge on a task card (tiny).
    TaskCardBadge,
    /// A standalone indicator (tiny).
    Indicator,
}

impl SlotLocation {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "status-bar" => Some(SlotLocation::StatusBar),
            "task-card-badge" => Some(SlotLocation::TaskCardBadge),
            "indicator" => Some(SlotLocation::Indicator),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            SlotLocation::StatusBar => "status-bar",
            SlotLocation::TaskCardBadge => "task-card-badge",
            SlotLocation::Indicator => "indicator",
        }
    }
    /// The hard maximum box the host allocates for this location. A plugin's
    /// requested size is clamped to this; content is truncated to fit.
    pub fn max_box(self) -> BoxSize {
        match self {
            SlotLocation::StatusBar => BoxSize::new(24, 1),
            SlotLocation::TaskCardBadge => BoxSize::new(12, 1),
            SlotLocation::Indicator => BoxSize::new(3, 1),
        }
    }
}

/// Clamp arbitrary frame text to a maximum character budget without splitting a
/// char. Shared with the activity-feed per-item frame clamp.
pub fn clamp_frame_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        text.chars().take(max_chars).collect()
    }
}

/// A slot placed by the host: the location, the clamped box, and the sanitized
/// per-surface content ready to composite inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedSlot {
    pub contribution_id: String,
    pub location: SlotLocation,
    /// The box the host actually allocated (clamped to the location max).
    pub box_size: BoxSize,
    /// Sanitized, width-clamped web content (present if the plugin sent web).
    pub web: Option<String>,
    /// Sanitized, width-clamped TUI content (present if the plugin sent tui).
    pub tui: Option<String>,
    /// Whether the plugin's requested box exceeded the location max (was clamped).
    pub clamped: bool,
}

impl PlacedSlot {
    /// Whether the placed content is within the location's size limit.
    pub fn within_limit(&self) -> bool {
        let max = self.location.max_box();
        let web_ok = self
            .web
            .as_deref()
            .map(|w| (UnicodeWidthStr::width(w) as u16) <= max.w)
            .unwrap_or(true);
        let tui_ok = self
            .tui
            .as_deref()
            .map(|t| (UnicodeWidthStr::width(t) as u16) <= max.w)
            .unwrap_or(true);
        self.box_size.w <= max.w && self.box_size.h <= max.h && web_ok && tui_ok
    }
}

/// The host slot placer: turns a plugin `slot/frame` into a placed, clamped,
/// sanitized inline widget. Returns `None` when the location is unknown.
pub fn place_slot(params: &SlotFrameParams) -> Option<PlacedSlot> {
    let location = SlotLocation::parse(&params.location)?;
    let max = location.max_box();
    let requested = params.box_size;
    let clamped = requested.w > max.w || requested.h > max.h;
    let box_size = BoxSize::new(requested.w.min(max.w), requested.h.min(max.h));
    let width = box_size.w as usize;

    // Sanitize (strip escape/control + neutralize markup), then hard-clamp each
    // surface's content to the allocated box width (no ellipsis — the box is tiny).
    let web = params
        .web
        .as_deref()
        .map(|w| clamp_display_width(&sanitize_item_text(w, None), width));
    let tui = params
        .tui
        .as_deref()
        .map(|t| clamp_display_width(&sanitize_item_text(t, None), width));

    Some(PlacedSlot {
        contribution_id: params.contribution_id.clone(),
        location,
        box_size,
        web,
        tui,
        clamped,
    })
}

// ---------------------------------------------------------------------------
// The `session-viewer.status-bar` location (protocol 1.1, `slot/upsert`).
// ---------------------------------------------------------------------------

/// The slot location of a session viewer status row widget
/// (`specs/Plugin-Framework.md` § Extension Points, `slot`;
/// `specs/Session-Viewer-Status-Bar.md` § Contributed widgets). Its content
/// arrives as `slot/upsert`, not as a frame.
pub const STATUS_BAR_SLOT_LOCATION: &str = "session-viewer.status-bar";

/// The most `slot/upsert` updates of one plugin the host applies in any one
/// second; it drops the rest (§ Contributed widgets).
pub const SLOT_UPDATES_PER_SECOND: usize = 4;

/// The titles a plugin's manifest gives its panels: each
/// `contributes.panels[]` entry's `title`, sanitized as the host sanitizes
/// all plugin text for a terminal, by panel id. A panel with no title, or one
/// that sanitizes to nothing, is absent, and the viewer titles its popup with
/// the panel's id (`specs/Session-Viewer-Status-Bar.md` § Contributed
/// widgets).
pub fn declared_panel_titles(manifest: &PluginManifest) -> BTreeMap<String, String> {
    manifest
        .extra
        .get("contributes")
        .and_then(|contributes| contributes.get("panels"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|panel| {
            let id = panel.get("id")?.as_str()?;
            let title = sanitize_terminal_text(panel.get("title")?.as_str()?);
            (!title.trim().is_empty()).then(|| (id.to_string(), title.trim().to_string()))
        })
        .collect()
}

/// The status row widgets a plugin's manifest declares: the ids of its
/// `contributes.slots[]` whose `location` is [`STATUS_BAR_SLOT_LOCATION`], in
/// manifest order. Entries of other locations, and malformed entries, are
/// not status row widgets.
pub fn declared_status_bar_widgets(manifest: &PluginManifest) -> Vec<String> {
    manifest
        .extra
        .get("contributes")
        .and_then(|contributes| contributes.get("slots"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|slot| {
            serde_json::from_value::<crate::messages::SlotContribution>(slot.clone()).ok()
        })
        .filter(|slot| slot.location == STATUS_BAR_SLOT_LOCATION)
        .map(|slot| slot.id)
        .collect()
}

/// The status row name of a slot contribution, `<plugin-id>.<slot-id>`, from
/// its `contributionId`, `<plugin-id>:<slot-id>`. `None` when the id has no
/// `:` or an empty half.
pub fn status_bar_widget_name(contribution_id: &str) -> Option<String> {
    let (plugin, slot) = contribution_id.split_once(':')?;
    (!plugin.is_empty() && !slot.is_empty()).then(|| format!("{plugin}.{slot}"))
}

/// The theme role of a form (`specs/TUI-Color-Theme.md`). An absent or
/// unknown role is [`ThemeRole::Text`]: a newer plugin's role never breaks an
/// older host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeRole {
    #[default]
    Text,
    Muted,
    Accent,
    Success,
    Warning,
    Error,
}

impl ThemeRole {
    /// The role a form's `style` names.
    pub fn parse(style: Option<&str>) -> Self {
        match style {
            Some("muted") => Self::Muted,
            Some("accent") => Self::Accent,
            Some("success") => Self::Success,
            Some("warning") => Self::Warning,
            Some("error") => Self::Error,
            _ => Self::Text,
        }
    }
}

/// What a click on a contributed widget does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusWidgetAction {
    /// Open the plugin's `panel` contribution with this id as a popup above
    /// the widget.
    Panel(String),
    /// Run the plugin's input command with this name.
    Command(String),
    /// Open this `http`/`https` link.
    Link(String),
    /// Send this `agent-harbor://` intent with the plugin's Extension as its
    /// origin (protocol 1.5, `specs/Intents.md` § A status row widget's
    /// `intent` action). The layer, not the viewer, decides whether it runs.
    Intent(String),
}

/// The longest intent URL an `intent` action may carry, in bytes.
pub const INTENT_ACTION_URL_MAX_BYTES: usize = 2048;

impl StatusWidgetAction {
    /// The action of an upsert's `action`; `None` for no action, an unknown
    /// kind, a missing target, or a link that is not `http`/`https` (a plugin
    /// cannot make the viewer open a local file or a custom scheme).
    pub fn from_wire(action: &crate::messages::SlotAction) -> Option<Self> {
        let target = |value: &Option<String>| {
            value
                .as_deref()
                .map(sanitize_terminal_text)
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        };
        match action.kind.as_str() {
            "panel" => target(&action.panel).map(Self::Panel),
            "command" => target(&action.command).map(Self::Command),
            "link" => target(&action.href)
                .filter(|href| href.starts_with("https://") || href.starts_with("http://"))
                .map(Self::Link),
            // Only an `agent-harbor://` URL of at most 2048 bytes; whether it
            // is one of the intent forms the layer decides, and a URL it
            // refuses then does nothing.
            "intent" => action
                .url
                .as_deref()
                .filter(|url| url.len() <= INTENT_ACTION_URL_MAX_BYTES)
                .filter(|url| {
                    url.get(..15)
                        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("agent-harbor://"))
                })
                .filter(|url| !url.chars().any(char::is_control))
                .map(|url| Self::Intent(url.to_string())),
            _ => None,
        }
    }
}

/// A status row widget as the host keeps it after a `slot/upsert`:
/// sanitized forms, widest first, with their roles; whether it is shown; and
/// its action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarWidget {
    /// `<plugin-id>.<slot-id>`.
    pub name: String,
    /// The plugin's id.
    pub plugin: String,
    pub visible: bool,
    /// Each form's sanitized text and role; forms that sanitize to nothing
    /// are dropped.
    pub forms: Vec<(String, ThemeRole)>,
    pub action: Option<StatusWidgetAction>,
}

impl StatusBarWidget {
    /// The widget an upsert describes, sanitized as the host sanitizes all
    /// plugin text for a terminal ([`sanitize_terminal_text`]); `None` for a
    /// malformed `contributionId`.
    pub fn from_upsert(params: &SlotUpsertParams) -> Option<Self> {
        let name = status_bar_widget_name(&params.contribution_id)?;
        let plugin = params.contribution_id.split(':').next()?.to_string();
        let forms = params
            .forms
            .iter()
            .map(|form| {
                (
                    sanitize_terminal_text(&form.text).trim().to_string(),
                    ThemeRole::parse(form.style.as_deref()),
                )
            })
            .filter(|(text, _)| !text.is_empty())
            .collect();
        Some(Self {
            name,
            plugin,
            visible: params.visible,
            forms,
            action: params.action.as_ref().and_then(StatusWidgetAction::from_wire),
        })
    }
}

/// The per-plugin update cap: at most [`SLOT_UPDATES_PER_SECOND`] updates in
/// any one-second window are admitted; the rest are dropped (not queued, so a
/// flooding plugin can never make the row lag behind it).
#[derive(Debug, Clone, Default)]
pub struct SlotUpdateCap {
    admitted: VecDeque<Instant>,
}

impl SlotUpdateCap {
    /// Whether an update arriving at `now` is admitted, recording it if so.
    pub fn admit(&mut self, now: Instant) -> bool {
        let window = Duration::from_secs(1);
        while self
            .admitted
            .front()
            .is_some_and(|&at| now.saturating_duration_since(at) >= window)
        {
            self.admitted.pop_front();
        }
        if self.admitted.len() >= SLOT_UPDATES_PER_SECOND {
            return false;
        }
        self.admitted.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(location: &str, w: u16, h: u16, web: &str, tui: &str) -> SlotFrameParams {
        SlotFrameParams {
            contribution_id: "repo-stats:badge".to_string(),
            location: location.to_string(),
            web: Some(web.to_string()),
            tui: Some(tui.to_string()),
            box_size: BoxSize::new(w, h),
            extra: Default::default(),
        }
    }

    #[test]
    fn places_within_limit_on_both_surfaces() {
        let placed = place_slot(&frame("task-card-badge", 6, 1, "PR 3", "PR 3")).unwrap();
        assert_eq!(placed.location, SlotLocation::TaskCardBadge);
        assert!(placed.within_limit());
        assert!(placed.web.is_some() && placed.tui.is_some());
        assert!(!placed.clamped);
    }

    #[test]
    fn oversized_request_is_clamped() {
        let placed = place_slot(&frame("indicator", 40, 5, "toolongtext", "toolongtext")).unwrap();
        assert!(placed.clamped);
        assert_eq!(placed.box_size, BoxSize::new(3, 1));
        assert!(placed.within_limit());
    }

    #[test]
    fn the_update_cap_admits_four_per_second_and_drops_the_rest() {
        let mut cap = SlotUpdateCap::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let admitted: Vec<bool> = [0, 10, 20, 30, 40, 990, 1000, 1005, 1500]
            .into_iter()
            .map(|ms| cap.admit(at(ms)))
            .collect();
        // Four in the first second; the fifth and sixth are dropped; at 1000
        // ms the first has left the window, at 1005 nothing else has, and by
        // 1500 the window holds only 1000.
        assert_eq!(
            admitted,
            [true, true, true, true, false, false, true, false, true]
        );
    }

    #[test]
    fn an_upsert_is_sanitized_and_its_link_must_be_http() {
        use crate::messages::{SlotAction, SlotForm};
        let form = |text: &str, style: Option<&str>| SlotForm {
            text: text.to_string(),
            style: style.map(str::to_string),
            extra: Default::default(),
        };
        let action = |kind: &str, href: &str| SlotAction {
            kind: kind.to_string(),
            panel: Some("detail".to_string()),
            command: None,
            href: Some(href.to_string()),
            url: None,
            extra: Default::default(),
        };
        let mut params = SlotUpsertParams {
            contribution_id: "repo-stats:ci".to_string(),
            viewer: None,
            visible: true,
            forms: vec![
                form("\x1b[2JCI \x1b[31mgreen\x07 <b>", Some("success")),
                form("\x1b[0m", None),
                form("CI", Some("sparkle")),
            ],
            action: Some(action("link", "file:///etc/passwd")),
            extra: Default::default(),
        };
        let widget = StatusBarWidget::from_upsert(&params).expect("well-formed id");
        assert_eq!(widget.name, "repo-stats.ci");
        assert_eq!(widget.plugin, "repo-stats");
        assert_eq!(
            widget.forms,
            vec![
                ("CI green <b>".to_string(), ThemeRole::Success),
                ("CI".to_string(), ThemeRole::Text),
            ]
        );
        assert_eq!(widget.action, None, "a file link is refused");
        params.action = Some(action("link", "https://ci.example/run/1"));
        assert_eq!(
            StatusBarWidget::from_upsert(&params).unwrap().action,
            Some(StatusWidgetAction::Link(
                "https://ci.example/run/1".to_string()
            ))
        );
        params.action = Some(action("panel", ""));
        assert_eq!(
            StatusBarWidget::from_upsert(&params).unwrap().action,
            Some(StatusWidgetAction::Panel("detail".to_string()))
        );
        params.contribution_id = "no-colon".to_string();
        assert!(StatusBarWidget::from_upsert(&params).is_none());
    }

    #[test]
    fn a_manifest_declares_its_status_bar_widgets_by_location() {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "repo-stats",
            "version": "1.0.0",
            "contributes": { "slots": [
                { "id": "ci", "location": "session-viewer.status-bar" },
                { "id": "badge", "location": "task-card-badge" },
                { "id": "broken" },
                { "id": "prs", "location": "session-viewer.status-bar" },
            ]},
        }))
        .unwrap();
        assert_eq!(declared_status_bar_widgets(&manifest), ["ci", "prs"]);
    }

    #[test]
    fn a_manifest_titles_its_panels() {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id": "ci-status",
            "version": "1.0.0",
            "contributes": { "panels": [
                { "id": "ci-detail", "title": "CI \u{1b}[31mruns\u{7}" },
                { "id": "untitled" },
                { "id": "blank", "title": "  " },
                { "title": "no id" },
            ]},
        }))
        .unwrap();
        let titles = declared_panel_titles(&manifest);
        assert_eq!(titles.len(), 1, "{titles:?}");
        assert_eq!(titles["ci-detail"], "CI runs", "sanitized");
    }

    #[test]
    fn unknown_location_rejected() {
        assert!(place_slot(&frame("nowhere", 3, 1, "x", "x")).is_none());
    }
}
