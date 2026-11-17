// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row widgets Extensions contribute
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ9, § Contributed widgets),
//! as the session viewer keeps them between the plugin host's messages and
//! the row it draws.
//!
//! A plugin declares its widgets in its manifest (`contributes.slots[]` of
//! location `session-viewer.status-bar`), which the host relays in its
//! `hello`; it fills them with `slot/upsert` (Plugin Protocol 1.1). This model
//! applies those messages under the rules of § Contributed widgets:
//!
//! - an update beyond 4 per second of one plugin is dropped
//!   ([`SlotUpdateCap`]);
//! - every text is sanitized as the host sanitizes plugin text for a
//!   terminal, so a widget never shows a control sequence
//!   ([`StatusBarWidget::from_upsert`]);
//! - a widget whose plugin has not answered, is not declared by its manifest,
//!   is hidden, or whose plugin is unhealthy (its host is down) takes no
//!   space ([`ContributedWidgets::shown`]).
//!
//! It also answers whether a template's `<plugin-id>.<widget-id>` names a
//! widget an enabled plugin contributes ([`ContributedWidgets::knows`]), which
//! decides whether the template is rejected (SVSB-AREQ8).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

use ah_plugin_protocol::messages::SlotUpsertParams;
use ah_plugin_protocol::relay::HostStatePayload;
use ah_plugin_protocol::sanitize_terminal_text;
use ah_plugin_protocol::slot::{
    SlotUpdateCap, StatusBarWidget, StatusWidgetAction, ThemeRole, status_bar_widget_name,
};

/// Whether a contributed widget name belongs to an enabled plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// A plugin the host runs for this viewer declares it.
    Yes,
    /// No enabled plugin declares it: the template naming it is rejected.
    No,
    /// The plugin host has not said which plugins it runs yet: the widget
    /// takes no space, and the template is not rejected for it yet.
    NotYet,
}

/// The contributed widgets a viewer knows, and the health of their plugins.
#[derive(Debug, Clone, Default)]
pub struct ContributedWidgets {
    /// Whether a plugin host feeds this viewer at all
    /// (`experimental.plugins` with a host). Without one, every contributed
    /// name is unknown.
    connected: bool,
    /// Each enabled plugin's declared status row widgets (slot ids), from the
    /// host's latest `hello`; `None` until the host has said it.
    declared: Option<BTreeMap<String, BTreeSet<String>>>,
    /// Whether the host is up: while it is down every plugin is unhealthy.
    host_up: bool,
    /// The latest content of each widget, by `<plugin-id>.<widget-id>`.
    widgets: BTreeMap<String, StatusBarWidget>,
    /// The update cap of each plugin.
    caps: HashMap<String, SlotUpdateCap>,
    /// Each panel's manifest title, by contribution id
    /// (`<plugin-id>:<panel-id>`), from the host's latest `hello`.
    panel_titles: BTreeMap<String, String>,
}

impl ContributedWidgets {
    /// A viewer fed by a plugin host that has not said `hello` yet.
    pub fn connected() -> Self {
        Self {
            connected: true,
            ..Self::default()
        }
    }

    /// Apply the host's state: `up` with the plugins of its `hello`, or down
    /// (its plugins unhealthy, their content gone until they upsert again).
    pub fn apply_host_state(&mut self, state: &HostStatePayload) {
        self.connected = true;
        self.host_up = state.up;
        self.declared = Some(
            state
                .plugins
                .iter()
                .map(|plugin| {
                    (
                        plugin.id.clone(),
                        plugin.status_bar_widgets.iter().cloned().collect(),
                    )
                })
                .collect(),
        );
        // The host sanitizes the titles; the viewer sanitizes them again, as
        // it does every other plugin text it draws, so a host that relays a
        // title unsanitized cannot put a control sequence in the popup's
        // border. A title that sanitizes to nothing is absent (the panel id
        // titles the popup).
        self.panel_titles = state
            .plugins
            .iter()
            .flat_map(|plugin| {
                plugin.panel_titles.iter().filter_map(move |(panel, title)| {
                    let title = sanitize_terminal_text(title).trim().to_string();
                    (!title.is_empty()).then(|| (format!("{}:{panel}", plugin.id), title))
                })
            })
            .collect();
        if !state.up {
            self.widgets.clear();
        }
        // A plugin no longer enabled leaves no widget behind.
        let declared = self.declared.as_ref().expect("just set");
        self.widgets.retain(|_, widget| declared.contains_key(&widget.plugin));
    }

    /// Apply one `slot/upsert` arriving at `now`. Returns whether it changed
    /// what the row may show: an update beyond its plugin's 4 per second, of
    /// a widget its manifest does not declare, or with a malformed id is
    /// dropped.
    pub fn apply_upsert(&mut self, params: &SlotUpsertParams, now: Instant) -> bool {
        let Some(widget) = StatusBarWidget::from_upsert(params) else {
            return false;
        };
        if self.knows(&widget.name) != Known::Yes {
            return false;
        }
        if !self.caps.entry(widget.plugin.clone()).or_default().admit(now) {
            return false;
        }
        let changed = self.widgets.get(&widget.name) != Some(&widget);
        self.widgets.insert(widget.name.clone(), widget);
        changed
    }

    /// Whether `name` (`<plugin-id>.<widget-id>`) is a widget an enabled
    /// plugin declares.
    pub fn knows(&self, name: &str) -> Known {
        if !self.connected {
            return Known::No;
        }
        let Some(declared) = &self.declared else {
            return Known::NotYet;
        };
        let Some((plugin, widget)) = name.rsplit_once('.') else {
            return Known::No;
        };
        if declared.get(plugin).is_some_and(|widgets| widgets.contains(widget)) {
            Known::Yes
        } else {
            Known::No
        }
    }

    /// The widget `name` as the row draws it now: `None` (no space) when its
    /// plugin has not answered, is unhealthy, or hides it, or when it has no
    /// form to show.
    pub fn shown(&self, name: &str) -> Option<&StatusBarWidget> {
        if !self.host_up || self.knows(name) != Known::Yes {
            return None;
        }
        self.widgets
            .get(name)
            .filter(|widget| widget.visible && !widget.forms.is_empty())
    }

    /// The action of the widget `name`, when it is shown.
    pub fn action(&self, name: &str) -> Option<&StatusWidgetAction> {
        self.shown(name).and_then(|widget| widget.action.as_ref())
    }

    /// The contribution id of the plugin's panel `panel_id`, as its frames
    /// carry it (`<plugin-id>:<panel-id>`), for the widget `name`.
    pub fn panel_contribution(name: &str, panel_id: &str) -> Option<String> {
        let (plugin, _) = name.rsplit_once('.')?;
        Some(format!("{plugin}:{panel_id}"))
    }

    /// The title of the panel `contribution_id` (`<plugin-id>:<panel-id>`)
    /// for its popup: the panel's `title` from its plugin's manifest, or its
    /// id when it has none (§ Contributed widgets).
    pub fn panel_title(&self, contribution_id: &str) -> String {
        self.panel_titles.get(contribution_id).cloned().unwrap_or_else(|| {
            contribution_id
                .split_once(':')
                .map_or(contribution_id, |(_, panel)| panel)
                .to_string()
        })
    }

    /// The row name of a slot contribution id (`<plugin-id>:<slot-id>`).
    pub fn name_of(contribution_id: &str) -> Option<String> {
        status_bar_widget_name(contribution_id)
    }
}

/// The theme color of a form's role.
pub fn role_color(role: ThemeRole, theme: &crate::theme::Theme) -> ratatui::style::Color {
    match role {
        ThemeRole::Text => theme.text,
        ThemeRole::Muted => theme.muted,
        ThemeRole::Accent => theme.accent,
        ThemeRole::Success => theme.success,
        ThemeRole::Warning => theme.warning,
        ThemeRole::Error => theme.error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_plugin_protocol::messages::SlotForm;
    use ah_plugin_protocol::relay::HostPlugin;
    use std::time::Duration;

    fn up(widgets: &[&str]) -> HostStatePayload {
        HostStatePayload {
            up: true,
            plugins: vec![HostPlugin {
                id: "ci-status".to_string(),
                status_bar_widgets: widgets.iter().map(|w| w.to_string()).collect(),
                panel_titles: Default::default(),
            }],
        }
    }

    fn upsert(slot: &str, text: &str, visible: bool) -> SlotUpsertParams {
        SlotUpsertParams {
            contribution_id: format!("ci-status:{slot}"),
            viewer: None,
            visible,
            forms: vec![SlotForm {
                text: text.to_string(),
                style: None,
                extra: Default::default(),
            }],
            action: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn a_widget_takes_space_only_when_declared_answered_visible_and_healthy() {
        let now = Instant::now();
        let mut widgets = ContributedWidgets::default();
        assert_eq!(widgets.knows("ci-status.ci"), Known::No, "no host");
        widgets = ContributedWidgets::connected();
        assert_eq!(widgets.knows("ci-status.ci"), Known::NotYet);
        widgets.apply_host_state(&up(&["ci"]));
        assert_eq!(widgets.knows("ci-status.ci"), Known::Yes);
        assert_eq!(widgets.knows("ci-status.other"), Known::No);
        assert!(widgets.shown("ci-status.ci").is_none(), "not answered yet");

        assert!(widgets.apply_upsert(&upsert("ci", "CI ok", true), now));
        assert_eq!(widgets.shown("ci-status.ci").unwrap().forms[0].0, "CI ok");
        assert!(
            !widgets.apply_upsert(&upsert("other", "x", true), now),
            "an undeclared widget is dropped"
        );

        widgets.apply_upsert(
            &upsert("ci", "CI ok", false),
            now + Duration::from_millis(1),
        );
        assert!(widgets.shown("ci-status.ci").is_none(), "hidden");

        widgets.apply_upsert(&upsert("ci", "CI ok", true), now + Duration::from_millis(2));
        let mut down = up(&["ci"]);
        down.up = false;
        widgets.apply_host_state(&down);
        assert!(widgets.shown("ci-status.ci").is_none(), "unhealthy");
        assert_eq!(
            widgets.knows("ci-status.ci"),
            Known::Yes,
            "a template naming it stays valid while the host restarts"
        );
        widgets.apply_host_state(&up(&["ci"]));
        assert!(
            widgets.shown("ci-status.ci").is_none(),
            "a restarted host's plugin has not answered yet"
        );
    }

    /// A panel popup is titled with the panel's manifest title, and with its
    /// id when the manifest gives it none (§ Contributed widgets).
    #[test]
    fn a_panel_is_titled_from_its_manifest_or_by_its_id() {
        let mut widgets = ContributedWidgets::connected();
        let mut state = up(&["ci"]);
        state.plugins[0].panel_titles.insert(
            "ci-detail".to_string(),
            "CI \u{1b}[31mruns\u{7}".to_string(),
        );
        state.plugins[0]
            .panel_titles
            .insert("blank".to_string(), " \u{1b}[0m ".to_string());
        widgets.apply_host_state(&state);
        assert_eq!(
            widgets.panel_title("ci-status:ci-detail"),
            "CI runs",
            "sanitized by the viewer as well as the host"
        );
        assert_eq!(widgets.panel_title("ci-status:blank"), "blank");
        assert_eq!(widgets.panel_title("ci-status:untitled"), "untitled");
    }

    #[test]
    fn updates_beyond_four_per_second_are_dropped() {
        let now = Instant::now();
        let mut widgets = ContributedWidgets::connected();
        widgets.apply_host_state(&up(&["ci"]));
        for n in 0..6 {
            widgets.apply_upsert(
                &upsert("ci", &format!("CI {n}"), true),
                now + Duration::from_millis(n),
            );
        }
        assert_eq!(
            widgets.shown("ci-status.ci").unwrap().forms[0].0,
            "CI 3",
            "the fifth and sixth update of the second are dropped"
        );
        widgets.apply_upsert(&upsert("ci", "CI 9", true), now + Duration::from_secs(1));
        assert_eq!(widgets.shown("ci-status.ci").unwrap().forms[0].0, "CI 9");
    }
}
