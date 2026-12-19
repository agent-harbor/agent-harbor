// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X1 — the Analytics screen as a **panel container** (TUI): focus routing,
//! resize on layout change, and scope/time-range broadcast to open panels.

use ah_plugin_protocol::container::{PanelContainer, Scope, TAB_STRIP_HEIGHT};
use ah_plugin_protocol::palette::{ColorDepth, Glyphs, PluginTheme, ThemeBase};
use ratatui::layout::Rect;

#[test]
fn test_tui_panel_focus_and_resize() {
    // A container holding two open panels in a stacked/tabbed layout.
    let area = Rect::new(0, 0, 40, 13);
    let mut c = PanelContainer::new(area, Scope::Session, "24h", "dark");

    let open_a = c.open("repo-stats:overview");
    let open_b = c.open("hello-panel:hello");
    // Opening carries the current scope/time-range/theme + content box.
    assert_eq!(open_a.surface, "tui");
    assert_eq!(open_a.scope.as_deref(), Some("session"));
    assert_eq!(open_a.time_range.as_deref(), Some("24h"));
    assert_eq!(open_a.theme.as_deref(), Some("dark"));
    // The content box is the area minus the one-row tab strip.
    assert_eq!(open_a.box_size.w, 40);
    assert_eq!(open_a.box_size.h, 13 - TAB_STRIP_HEIGHT);
    assert_eq!(open_b.box_size, open_a.box_size);

    // Focus starts on the first-opened panel.
    assert_eq!(c.focused_id(), Some("repo-stats:overview"));

    // --- Key events route ONLY to the focused panel ---
    let ev = c.handle_key("Enter").expect("a focused panel receives the key");
    assert_eq!(ev.contribution_id, "repo-stats:overview");
    assert_eq!(ev.event.event_type, "key");
    assert_eq!(ev.event.name.as_deref(), Some("Enter"));

    // Move focus; now the OTHER panel — and only it — receives keys.
    c.focus_next();
    assert_eq!(c.focused_id(), Some("hello-panel:hello"));
    let ev2 = c.handle_key("j").expect("the newly focused panel receives the key");
    assert_eq!(ev2.contribution_id, "hello-panel:hello");
    // The previously focused panel is not targeted by this key.
    assert_ne!(ev2.contribution_id, "repo-stats:overview");

    // Focusing an unknown id is a no-op and does not steal focus.
    assert!(!c.focus("nope:nope"));
    assert_eq!(c.focused_id(), Some("hello-panel:hello"));

    // --- A layout change delivers contribution/resize with the new box dims ---
    let resizes = c.set_area(Rect::new(0, 0, 60, 21));
    // Every open panel whose box changed gets exactly one resize.
    assert_eq!(resizes.len(), 2);
    for r in &resizes {
        assert_eq!(r.box_size.w, 60);
        assert_eq!(r.box_size.h, 21 - TAB_STRIP_HEIGHT);
    }
    let targeted: Vec<&str> = resizes.iter().map(|r| r.contribution_id.as_str()).collect();
    assert!(targeted.contains(&"repo-stats:overview"));
    assert!(targeted.contains(&"hello-panel:hello"));

    // A no-op re-layout (same area) delivers no resize churn.
    assert!(c.set_area(Rect::new(0, 0, 60, 21)).is_empty());
}

#[test]
fn test_scope_and_timerange_events_delivered() {
    let area = Rect::new(0, 0, 50, 20);
    let mut c = PanelContainer::new(area, Scope::Session, "24h", "dark");
    c.open("repo-stats:overview");
    c.open("hello-panel:hello");

    // Switching scope in the container delivers a `scope` event to EVERY panel.
    let scope_events = c.set_scope(Scope::Project);
    assert_eq!(scope_events.len(), 2);
    for ev in &scope_events {
        assert_eq!(ev.event.event_type, "scope");
        assert_eq!(ev.event.value, Some(serde_json::json!("project")));
    }
    let scoped: Vec<&str> = scope_events.iter().map(|e| e.contribution_id.as_str()).collect();
    assert!(scoped.contains(&"repo-stats:overview"));
    assert!(scoped.contains(&"hello-panel:hello"));
    assert_eq!(c.scope(), Scope::Project);

    // Switching the time range delivers a `timeRange` event to every panel.
    let tr_events = c.set_time_range("7d");
    assert_eq!(tr_events.len(), 2);
    for ev in &tr_events {
        assert_eq!(ev.event.event_type, "timeRange");
        assert_eq!(ev.event.value, Some(serde_json::json!("7d")));
    }
    assert_eq!(c.time_range(), "7d");

    // Theme changes are broadcast the same way, as `{ base, depth, glyphs }`.
    let light = PluginTheme {
        base: ThemeBase::Light,
        depth: ColorDepth::Ansi256,
        glyphs: Glyphs::Ascii,
    };
    let theme_events = c.set_theme(light);
    assert_eq!(theme_events.len(), 2);
    for ev in &theme_events {
        assert_eq!(ev.event.event_type, "theme");
        assert_eq!(
            ev.event.value,
            Some(serde_json::json!({ "base": "light", "depth": "256", "glyphs": "ascii" }))
        );
    }
    assert_eq!(c.theme(), light);
    // `contribution/open` keeps naming the base as a string.
    assert_eq!(c.open("later:panel").theme.as_deref(), Some("light"));
}
