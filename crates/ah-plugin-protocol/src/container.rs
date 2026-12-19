// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Analytics screen as a **panel container** (the TUI half).
//!
//! X1 turns the Analytics screen into a container that lays panel contributions
//! out, owns the scope tab strip (session/project/global) and the time range, and
//! forwards `contribution/open`, `scope`, `timeRange`, `theme`, resize, and key
//! events to the plugins. Agent Harbor owns **all** layout: the container
//! allocates each contribution a `Rect`, tracks focus, and routes input — the
//! plugin owns only its box's content.
//!
//! On the TUI the layout is **stacked/tabbed**: a one-row tab strip names the
//! open panels and the focused panel gets the remaining content `Rect`. Only the
//! focused panel receives key events; a layout change re-sizes the open panels
//! and emits `contribution/resize`. This module is pure logic (no rendering side
//! effects) so it is deterministic and fast to test; `ah-tui` drives it and
//! composites the resulting frames via [`crate::compositor`].
//!
//! Everything is gated behind `experimental.plugins` at the call sites; the
//! container is never constructed on the default product.

use ratatui::layout::Rect;

use crate::messages::{
    BoxSize, ContributionEventParams, ContributionOpenParams, ContributionResizeParams,
    EventPayload,
};
use crate::palette::{ColorDepth, Glyphs, PluginTheme, ThemeBase};
use serde_json::{Map, Value};

/// One open panel contribution and its current host-allocated box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPanel {
    pub contribution_id: String,
    pub box_size: BoxSize,
}

/// The container-owned scope tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Session,
    Project,
    Global,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Session => "session",
            Scope::Project => "project",
            Scope::Global => "global",
        }
    }
}

/// The height, in rows, of the scope/panel tab strip the container owns.
pub const TAB_STRIP_HEIGHT: u16 = 1;

/// The Analytics panel container (TUI: stacked/tabbed `Rect`s).
#[derive(Debug, Clone)]
pub struct PanelContainer {
    area: Rect,
    panels: Vec<OpenPanel>,
    focus: usize,
    scope: Scope,
    time_range: String,
    theme: PluginTheme,
}

impl PanelContainer {
    /// Create a container occupying `area`, with initial scope/time-range/theme.
    /// `theme` names the base (`"light"` is light, anything else dark); the
    /// rung and glyphs start at `truecolor` and `unicode` until
    /// [`set_theme`](Self::set_theme) says otherwise.
    pub fn new(
        area: Rect,
        scope: Scope,
        time_range: impl Into<String>,
        theme: impl Into<String>,
    ) -> Self {
        Self {
            area,
            panels: Vec::new(),
            focus: 0,
            scope,
            time_range: time_range.into(),
            theme: PluginTheme {
                base: ThemeBase::from_name(&theme.into()),
                depth: ColorDepth::TrueColor,
                glyphs: Glyphs::Unicode,
            },
        }
    }

    /// The full container area (including the tab strip).
    pub fn area(&self) -> Rect {
        self.area
    }

    /// The content `Rect` (area minus the tab strip) panels render into.
    pub fn content_rect(&self) -> Rect {
        let h = self.area.height.saturating_sub(TAB_STRIP_HEIGHT);
        Rect::new(
            self.area.x,
            self.area.y.saturating_add(TAB_STRIP_HEIGHT),
            self.area.width,
            h,
        )
    }

    /// The current box size a panel is given (the content rect's dimensions).
    fn content_box(&self) -> BoxSize {
        let r = self.content_rect();
        BoxSize::new(r.width, r.height)
    }

    /// Open a panel contribution into the container, returning the
    /// `contribution/open` params to send to the host. The panel is given the
    /// content box and, if it is the first panel, receives focus.
    pub fn open(&mut self, contribution_id: impl Into<String>) -> ContributionOpenParams {
        let contribution_id = contribution_id.into();
        let box_size = self.content_box();
        self.panels.push(OpenPanel {
            contribution_id: contribution_id.clone(),
            box_size,
        });
        ContributionOpenParams {
            contribution_id,
            surface: "tui".to_string(),
            viewer: None,
            box_size,
            scope: Some(self.scope.as_str().to_string()),
            time_range: Some(self.time_range.clone()),
            theme: Some(self.theme.base.as_str().to_string()),
            session: None,
            view: None,
            extra: Map::new(),
        }
    }

    /// The open panels, in tab order.
    pub fn panels(&self) -> &[OpenPanel] {
        &self.panels
    }

    /// The index of the focused panel.
    pub fn focus_index(&self) -> usize {
        self.focus
    }

    /// The contribution id of the focused panel, if any.
    pub fn focused_id(&self) -> Option<&str> {
        self.panels.get(self.focus).map(|p| p.contribution_id.as_str())
    }

    /// Move focus to the next panel (wraps). No-op with zero/one panel.
    pub fn focus_next(&mut self) {
        if !self.panels.is_empty() {
            self.focus = (self.focus + 1) % self.panels.len();
        }
    }

    /// Move focus to the previous panel (wraps).
    pub fn focus_prev(&mut self) {
        if !self.panels.is_empty() {
            self.focus = (self.focus + self.panels.len() - 1) % self.panels.len();
        }
    }

    /// Focus a specific contribution by id; returns whether it was found.
    pub fn focus(&mut self, contribution_id: &str) -> bool {
        if let Some(i) = self.panels.iter().position(|p| p.contribution_id == contribution_id) {
            self.focus = i;
            true
        } else {
            false
        }
    }

    /// Route a key event to the **focused** panel only. Returns the
    /// `contribution/event` params targeted at the focused contribution, or
    /// `None` when no panel is focused. Non-focused panels never receive keys.
    pub fn handle_key(&self, key: &str) -> Option<ContributionEventParams> {
        let id = self.focused_id()?;
        Some(ContributionEventParams {
            contribution_id: id.to_string(),
            surface: "tui".to_string(),
            event: EventPayload {
                event_type: "key".to_string(),
                name: Some(key.to_string()),
                value: None,
                extra: Map::new(),
            },
            extra: Map::new(),
        })
    }

    /// Re-lay-out for a new container area. Updates every open panel's box and
    /// returns a `contribution/resize` for each panel whose box actually changed.
    pub fn set_area(&mut self, area: Rect) -> Vec<ContributionResizeParams> {
        self.area = area;
        let new_box = self.content_box();
        let mut out = Vec::new();
        for panel in &mut self.panels {
            if panel.box_size != new_box {
                panel.box_size = new_box;
                out.push(ContributionResizeParams {
                    contribution_id: panel.contribution_id.clone(),
                    box_size: new_box,
                    extra: Map::new(),
                });
            }
        }
        out
    }

    /// Change the container scope, delivering a `scope` `contribution/event` to
    /// **every** open panel (the container owns the scope tab strip).
    pub fn set_scope(&mut self, scope: Scope) -> Vec<ContributionEventParams> {
        self.scope = scope;
        self.broadcast("scope", "scope", Value::String(scope.as_str().to_string()))
    }

    /// Change the container time range, delivering a `timeRange` event to all panels.
    pub fn set_time_range(
        &mut self,
        time_range: impl Into<String>,
    ) -> Vec<ContributionEventParams> {
        let tr = time_range.into();
        self.time_range = tr.clone();
        self.broadcast("timeRange", "timeRange", Value::String(tr))
    }

    /// Change the container theme, delivering a `theme` event to all panels,
    /// with the value `{ base, depth, glyphs }`
    /// (`specs/Design-System/UI-Kit.md` § "`ah-tui-kit`: the TUI side").
    pub fn set_theme(&mut self, theme: PluginTheme) -> Vec<ContributionEventParams> {
        self.theme = theme;
        self.broadcast("theme", "theme", theme.to_value())
    }

    /// The current scope.
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The current time range.
    pub fn time_range(&self) -> &str {
        &self.time_range
    }

    /// The current theme: its base, rung and glyph set.
    pub fn theme(&self) -> PluginTheme {
        self.theme
    }

    /// Deliver an event of `event_type` (with `name`/`value`) to every open panel.
    fn broadcast(
        &self,
        event_type: &str,
        name: &str,
        value: Value,
    ) -> Vec<ContributionEventParams> {
        self.panels
            .iter()
            .map(|p| ContributionEventParams {
                contribution_id: p.contribution_id.clone(),
                surface: "tui".to_string(),
                event: EventPayload {
                    event_type: event_type.to_string(),
                    name: Some(name.to_string()),
                    value: Some(value.clone()),
                    extra: Map::new(),
                },
                extra: Map::new(),
            })
            .collect()
    }
}
