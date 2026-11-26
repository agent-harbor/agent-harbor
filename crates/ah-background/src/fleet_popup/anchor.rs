// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the Fleet popup opens (specs/Fleet-Balance/Fleet-Popup.md § Window):
//! anchored to the tray icon, below it on a top menu bar or panel, above it
//! on a bottom taskbar, beside it on a side panel, kept inside the work area
//! of the icon's monitor, and at the pointer where the platform does not
//! report the icon's position (some StatusNotifierItem hosts).
//!
//! [`anchor_popup`] is a pure function of the icon's rectangle (or the
//! pointer), the monitors and the popup's size, so every edge and every
//! monitor arrangement is tested without a display. All coordinates are
//! physical pixels in the desktop's coordinate space (origin at the top left
//! of the primary monitor, y downwards), which is what the tray backends
//! report (tray-icon's `Rect` and click position on macOS and Windows; the
//! `x`, `y` of a StatusNotifierItem `Activate` on Linux) and what winit
//! reports for monitors.

/// A point on the desktop, in physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenPoint {
    pub x: i32,
    pub y: i32,
}

/// A rectangle on the desktop, in physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    pub fn right(&self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    pub fn contains(&self, point: ScreenPoint) -> bool {
        point.x >= self.x && point.x < self.right() && point.y >= self.y && point.y < self.bottom()
    }

    pub fn contains_rect(&self, other: &ScreenRect) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// The part of `self` inside `other`; `None` when they do not overlap.
    pub fn intersection(&self, other: &ScreenRect) -> Option<ScreenRect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        let width = u32::try_from(i64::from(right) - i64::from(x)).ok().filter(|w| *w > 0)?;
        let height = u32::try_from(i64::from(bottom) - i64::from(y)).ok().filter(|h| *h > 0)?;
        Some(ScreenRect {
            x,
            y,
            width,
            height,
        })
    }

    fn center(&self) -> ScreenPoint {
        ScreenPoint {
            x: self.x.saturating_add_unsigned(self.width / 2),
            y: self.y.saturating_add_unsigned(self.height / 2),
        }
    }
}

/// What the platform reported about where the tray was clicked. Both parts
/// are optional: Linux StatusNotifierItem hosts report only the pointer
/// (and some report `0, 0`, which is treated as unreported), the menu's
/// "Fleet overview…" item and the hotkey report nothing new.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrayAnchor {
    /// The tray icon's rectangle (tray-icon's `rect` on macOS and Windows).
    pub icon: Option<ScreenRect>,
    /// The pointer at the click.
    pub pointer: Option<ScreenPoint>,
}

/// One monitor: its bounds, the part of it windows may use, and its scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorArea {
    pub bounds: ScreenRect,
    /// The bounds without the menu bar, panels and taskbars, as the platform
    /// reports them (`work_area.rs`). Where it reports none (Wayland), or
    /// asking fails, the caller passes the bounds.
    pub work_area: ScreenRect,
    /// Physical pixels per logical pixel.
    pub scale: f64,
}

/// The popup's top-left corner for `anchor`, or `None` when nothing places
/// it (no monitor is known), in which case the window manager does.
///
/// - The reference is the icon's rectangle, else the pointer as a point,
///   else the top-right corner of the first monitor's work area (where the
///   tray sits on macOS and on most Linux panels).
/// - The monitor is the one holding the reference's centre, else the one
///   nearest to it. The popup's logical size is scaled by that monitor's
///   scale.
/// - A reference left or right of the work area (a side panel) puts the
///   popup beside it; otherwise a reference in the monitor's top half puts
///   it below (a top bar), in the bottom half above (a bottom taskbar),
///   centred on the reference.
/// - The result is clamped inside the work area; a popup larger than the
///   work area keeps its top-left corner inside it.
pub fn anchor_popup(
    anchor: &TrayAnchor,
    monitors: &[MonitorArea],
    popup_logical: (f32, f32),
) -> Option<ScreenPoint> {
    let first = monitors.first()?;
    let reference = match (anchor.icon, anchor.pointer) {
        (Some(icon), _) => icon,
        (None, Some(pointer)) => ScreenRect {
            x: pointer.x,
            y: pointer.y,
            width: 0,
            height: 0,
        },
        // Inside the corner, so that it falls on this monitor and not on a
        // neighbour to its right.
        (None, None) => ScreenRect {
            x: first.work_area.right() - 1,
            y: first.work_area.y,
            width: 0,
            height: 0,
        },
    };
    let centre = reference.center();
    let monitor = monitors
        .iter()
        .find(|monitor| monitor.bounds.contains(centre))
        .or_else(|| monitors.iter().min_by_key(|monitor| distance_sq(&monitor.bounds, centre)))?;
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let size = |logical: f32| (f64::from(logical.max(0.0)) * scale).round() as i64;
    let (width, height) = (size(popup_logical.0), size(popup_logical.1));

    let work = monitor.work_area;
    let bounds = monitor.bounds;
    let (cx, cy) = (i64::from(centre.x), i64::from(centre.y));
    // A side panel is a strip of the monitor left or right of the work area
    // that holds the reference.
    let left_panel = work.x > bounds.x && reference.right() <= work.x;
    let right_panel = work.right() < bounds.right() && reference.x >= work.right();
    let (x, y) = if left_panel {
        (i64::from(reference.right()), cy - height / 2)
    } else if right_panel {
        (i64::from(reference.x) - width, cy - height / 2)
    } else if centre.y < bounds.center().y {
        (cx - width / 2, i64::from(reference.bottom()))
    } else {
        (cx - width / 2, i64::from(reference.y) - height)
    };
    // Clamped inside the work area; the top-left corner wins when the popup
    // is larger than it.
    let clamp = |value: i64, low: i32, high: i64| value.min(high).max(i64::from(low));
    let x = clamp(x, work.x, i64::from(work.right()) - width);
    let y = clamp(y, work.y, i64::from(work.bottom()) - height);
    Some(ScreenPoint {
        x: i32::try_from(x).unwrap_or(work.x),
        y: i32::try_from(y).unwrap_or(work.y),
    })
}

/// Squared distance from `point` to the nearest point of `rect`.
fn distance_sq(rect: &ScreenRect, point: ScreenPoint) -> i64 {
    let axis = |value: i32, low: i32, high: i32| {
        let value = i64::from(value);
        if value < i64::from(low) {
            i64::from(low) - value
        } else if value >= i64::from(high) {
            value - i64::from(high) + 1
        } else {
            0
        }
    };
    let dx = axis(point.x, rect.x, rect.right());
    let dy = axis(point.y, rect.y, rect.bottom());
    dx * dx + dy * dy
}
