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

use crate::messages::{BoxSize, SlotFrameParams};
use crate::sanitize::{clamp_display_width, sanitize_item_text};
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
    fn unknown_location_rejected() {
        assert!(place_slot(&frame("nowhere", 3, 1, "x", "x")).is_none());
    }
}
