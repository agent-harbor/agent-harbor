// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The work area of each monitor: its bounds without the menu bar, panels
//! and taskbars (specs/Fleet-Balance/Fleet-Popup.md § Window, "kept inside
//! the work area of the icon's monitor"). winit 0.30 reports only each
//! monitor's bounds, so the work area is asked of the platform directly:
//!
//! - macOS: `NSScreen.visibleFrame` against `NSScreen.frame`
//!   (<https://developer.apple.com/documentation/appkit/nsscreen/visibleframe>).
//! - Windows: `GetMonitorInfoW`'s `rcWork` against `rcMonitor`
//!   (<https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-monitorinfo>).
//! - X11: the root window's `_NET_WORKAREA` for the current desktop
//!   (<https://specifications.freedesktop.org/wm-spec/latest/ar01s03.html#id-1.4.15>),
//!   clipped to each monitor. EWMH gives one rectangle for the whole root
//!   window, so a panel on one monitor of several can shrink it more than
//!   that monitor needs; that is what the window manager reports.
//! - Wayland: none. A client cannot place its window there; the compositor
//!   places the popup.
//!
//! On macOS and Windows the work area is taken as insets from the bounds the
//! platform reports, and those insets are applied to winit's bounds, so the
//! result is in winit's coordinates (physical pixels, y downwards) whatever
//! coordinate space the platform answers in.

use slint::winit_030::winit::{monitor::MonitorHandle, window::Window};

use super::anchor::ScreenRect;

/// The work area of each of `monitors` (each with its bounds as winit
/// reports them), in order: `None` where the platform reports none. An
/// error is a failed platform query; the caller then uses the bounds.
#[cfg(target_os = "linux")]
pub(super) fn work_areas(
    window: &Window,
    monitors: &[(MonitorHandle, ScreenRect)],
) -> anyhow::Result<Vec<Option<ScreenRect>>> {
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

    let on_x11 = matches!(
        window.display_handle().map(|handle| handle.as_raw()),
        Ok(RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_))
    );
    if !on_x11 {
        return Ok(vec![None; monitors.len()]);
    }
    // The display winit connected to (`DISPLAY`).
    let desktop = x11_desktop_work_area(None)?;
    Ok(monitors
        .iter()
        .map(|(_, bounds)| desktop.map(|desktop| x11_monitor_work_area(*bounds, desktop)))
        .collect())
}

#[cfg(target_os = "macos")]
pub(super) fn work_areas(
    _window: &Window,
    monitors: &[(MonitorHandle, ScreenRect)],
) -> anyhow::Result<Vec<Option<ScreenRect>>> {
    use anyhow::Context;
    use objc2::{msg_send, runtime::AnyObject};
    use objc2_foundation::NSRect;
    use slint::winit_030::winit::platform::macos::MonitorHandleExtMacOS;

    monitors
        .iter()
        .map(|(monitor, bounds)| {
            let screen = monitor
                .ns_screen()
                .context("the monitor has no NSScreen (it was disconnected)")?;
            // SAFETY: winit hands out the NSScreen AppKit holds for the
            // monitor, and the event loop (the main thread) is where this
            // runs; `frame` and `visibleFrame` are plain NSRect getters.
            let (frame, visible): (NSRect, NSRect) = unsafe {
                let screen = &*screen.cast::<AnyObject>();
                (msg_send![screen, frame], msg_send![screen, visibleFrame])
            };
            // Cocoa's y axis points up: the top inset is above the visible
            // frame's top edge.
            let scale = monitor.scale_factor();
            let points = |value: f64| (value * scale).round() as i64;
            Ok(Some(inset(
                *bounds,
                points(visible.origin.x - frame.origin.x),
                points(
                    (frame.origin.y + frame.size.height) - (visible.origin.y + visible.size.height),
                ),
                points(
                    (frame.origin.x + frame.size.width) - (visible.origin.x + visible.size.width),
                ),
                points(visible.origin.y - frame.origin.y),
            )))
        })
        .collect()
}

#[cfg(target_os = "windows")]
pub(super) fn work_areas(
    _window: &Window,
    monitors: &[(MonitorHandle, ScreenRect)],
) -> anyhow::Result<Vec<Option<ScreenRect>>> {
    use slint::winit_030::winit::platform::windows::MonitorHandleExtWindows;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};

    monitors
        .iter()
        .map(|(monitor, bounds)| {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: `info` is a MONITORINFO with its size set, as the call
            // requires; the handle is winit's for a live monitor, and a stale
            // one makes the call fail rather than misbehave.
            let ok = unsafe { GetMonitorInfoW(monitor.hmonitor() as HMONITOR, &mut info) };
            if ok == 0 {
                anyhow::bail!(
                    "GetMonitorInfoW failed: {}",
                    std::io::Error::last_os_error()
                );
            }
            let (whole, work) = (info.rcMonitor, info.rcWork);
            Ok(Some(inset(
                *bounds,
                i64::from(work.left - whole.left),
                i64::from(work.top - whole.top),
                i64::from(whole.right - work.right),
                i64::from(whole.bottom - work.bottom),
            )))
        })
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(super) fn work_areas(
    _window: &Window,
    monitors: &[(MonitorHandle, ScreenRect)],
) -> anyhow::Result<Vec<Option<ScreenRect>>> {
    Ok(vec![None; monitors.len()])
}

/// `bounds` less the given insets, each clamped so the result stays inside
/// `bounds` (a platform answer that does not fit leaves that edge alone).
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn inset(bounds: ScreenRect, left: i64, top: i64, right: i64, bottom: i64) -> ScreenRect {
    let width = i64::from(bounds.width);
    let height = i64::from(bounds.height);
    let fits = |near: i64, far: i64, size: i64| {
        if near >= 0 && far >= 0 && near + far < size {
            (near, far)
        } else {
            (0, 0)
        }
    };
    let (left, right) = fits(left, right, width);
    let (top, bottom) = fits(top, bottom, height);
    ScreenRect {
        x: bounds.x.saturating_add(i32::try_from(left).unwrap_or(0)),
        y: bounds.y.saturating_add(i32::try_from(top).unwrap_or(0)),
        width: u32::try_from(width - left - right).unwrap_or(bounds.width),
        height: u32::try_from(height - top - bottom).unwrap_or(bounds.height),
    }
}

/// The current desktop's `_NET_WORKAREA` on the root window of `display`
/// (`None`: the `DISPLAY` variable's), in root-window pixels. `Ok(None)`
/// when the window manager sets none (no EWMH window manager runs).
#[cfg(target_os = "linux")]
pub fn x11_desktop_work_area(display: Option<&str>) -> anyhow::Result<Option<ScreenRect>> {
    use anyhow::Context;
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt},
    };

    let (connection, screen) = x11rb::connect(display).context("connecting to the X server")?;
    let root = connection
        .setup()
        .roots
        .get(screen)
        .context("the X server has no such screen")?
        .root;
    // `only_if_exists`: an atom nobody interned names no property.
    let atom = |name: &str| -> anyhow::Result<Option<u32>> {
        let atom = connection
            .intern_atom(true, name.as_bytes())
            .with_context(|| format!("looking up {name}"))?
            .reply()
            .with_context(|| format!("looking up {name}"))?
            .atom;
        Ok((atom != x11rb::NONE).then_some(atom))
    };
    let cardinals = |property: u32, offset: u32, length: u32| -> anyhow::Result<Vec<u32>> {
        let reply = connection
            .get_property(false, root, property, AtomEnum::CARDINAL, offset, length)
            .context("reading a root window property")?
            .reply()
            .context("reading a root window property")?;
        Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
    };
    let Some(work_area) = atom("_NET_WORKAREA")? else {
        return Ok(None);
    };
    let desktop = match atom("_NET_CURRENT_DESKTOP")? {
        Some(current) => cardinals(current, 0, 1)?.first().copied().unwrap_or(0),
        None => 0,
    };
    // Four CARDINALs (x, y, width, height) per desktop.
    let values = cardinals(work_area, desktop.saturating_mul(4), 4)?;
    let &[x, y, width, height] = values.as_slice() else {
        return Ok(None);
    };
    if width == 0 || height == 0 {
        return Ok(None);
    }
    Ok(Some(ScreenRect {
        x: i32::try_from(x).context("_NET_WORKAREA x")?,
        y: i32::try_from(y).context("_NET_WORKAREA y")?,
        width,
        height,
    }))
}

/// The part of the desktop's work area on the monitor with `bounds`; the
/// bounds when the work area misses the monitor altogether.
pub fn x11_monitor_work_area(bounds: ScreenRect, desktop: ScreenRect) -> ScreenRect {
    bounds.intersection(&desktop).unwrap_or(bounds)
}
