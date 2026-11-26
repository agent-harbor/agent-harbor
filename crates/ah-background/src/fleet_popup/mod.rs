// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet popup of the Background Process (STL-M12;
//! specs/Fleet-Balance/Fleet-Popup.md, presenting
//! specs/Fleet-Balance/Fleet-Summary.md § Tray presentation).
//!
//! - [`reads`]: the daemon's reads as private wire types, and the shared
//!   fixtures that carry them.
//! - [`derive`]: the summary's derivations, ported from the WebUI.
//! - [`plot`]: the indicator plots' path geometry.
//! - [`view_model`]: the rows the window draws.
//! - This module: the window's lifetime (created on open, destroyed after
//!   `AH_BACKGROUND_POPUP_KEEP_SECS` hidden, Fleet-Popup.md § Footprint), and
//!   the capture mode that renders every case for review.
//!
//! - [`anchor`]: where the popup opens (STL-M13).
//!
//! The tray, the menu and the hotkey open it through
//! [`apply_tray_popup_action`] (STL-M13); the live feed is STL-M14.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};

use anyhow::Context;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

pub mod anchor;
pub(crate) mod derive;
pub(crate) mod plot;
pub(crate) mod reads;
pub mod view_model;
pub mod work_area;

#[cfg(test)]
mod tests;

use crate::{
    FleetPlotLine, FleetPopupLink, FleetPopupRow, FleetPopupStyle, FleetPopupWindow, Theme,
    WindowFocus,
};
use anchor::{MonitorArea, ScreenRect, TrayAnchor, anchor_popup};
use reads::PopupInput;
use view_model::{PopupMetrics, PopupTarget, PopupView, build_popup_view};

/// Seconds a hidden popup window is kept before it is destroyed.
pub const POPUP_KEEP_SECS_ENV_VAR: &str = "AH_BACKGROUND_POPUP_KEEP_SECS";
pub const DEFAULT_POPUP_KEEP: Duration = Duration::from_secs(300);
/// A longer keep is refused: the window's memory would stay for good.
pub const MAX_POPUP_KEEP: Duration = Duration::from_secs(24 * 60 * 60);
pub const FLEET_POPUP_CAPTURE_THEMES: &[&str] = &["dark", "light"];
/// How long after focus loss closed the popup a click on the tray icon
/// counts as the second click that closed it: the click on the icon is what
/// took the focus away, and it reaches the process after the deactivation.
pub const POPUP_REOPEN_GUARD: Duration = Duration::from_millis(400);

/// The keep time from the variable's value, and a warning when the value is
/// not a whole number of seconds within `0..=86400` (the default is used).
pub fn parse_popup_keep(value: Option<&str>) -> (Duration, Option<String>) {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return (DEFAULT_POPUP_KEEP, None);
    };
    match value.parse::<u64>() {
        Ok(secs) if Duration::from_secs(secs) <= MAX_POPUP_KEEP => {
            (Duration::from_secs(secs), None)
        }
        _ => (
            DEFAULT_POPUP_KEEP,
            Some(format!(
                "{POPUP_KEEP_SECS_ENV_VAR}={value} is not a number of seconds up to {}; using {}",
                MAX_POPUP_KEEP.as_secs(),
                DEFAULT_POPUP_KEEP.as_secs()
            )),
        ),
    }
}

/// The keep time from the environment, warning on a bad value.
pub fn popup_keep_from_env() -> Duration {
    let value = std::env::var(POPUP_KEEP_SECS_ENV_VAR).ok();
    let (keep, warning) = parse_popup_keep(value.as_deref());
    if let Some(warning) = warning {
        crate::write_diagnostic(format_args!("ah-background: {warning}"));
    }
    keep
}

fn slint_rows(view: &PopupView) -> (Vec<FleetPopupRow>, Vec<PopupTarget>) {
    let mut targets = Vec::new();
    let mut index_of = |target: &Option<PopupTarget>| -> i32 {
        match target {
            Some(target) => {
                targets.push(target.clone());
                targets.len() as i32 - 1
            }
            None => -1,
        }
    };
    let rows = view
        .rows
        .iter()
        .map(|row| {
            let target = index_of(&row.target);
            let links: Vec<FleetPopupLink> = row
                .links
                .iter()
                .map(|link| FleetPopupLink {
                    text: SharedString::from(link.text.as_str()),
                    target: index_of(&Some(link.target.clone())),
                })
                .collect();
            let lines: Vec<FleetPlotLine> = row
                .lines
                .iter()
                .map(|line| FleetPlotLine {
                    commands: SharedString::from(line.commands.as_str()),
                    role: SharedString::from(line.role.key()),
                    weight: SharedString::from(line.weight.key()),
                })
                .collect();
            FleetPopupRow {
                kind: row.kind.key().into(),
                text: row.text.as_str().into(),
                detail: row.detail.as_str().into(),
                role: row.role.key().into(),
                value: row.value.as_str().into(),
                value_role: row.value_role.key().into(),
                fraction: row.fraction,
                rule: row.rule,
                strong: row.strong,
                unavailable: row.unavailable,
                lines: ModelRc::new(VecModel::from(lines)),
                note: row.note.as_str().into(),
                target,
                accessible: row.accessible.as_str().into(),
                links: ModelRc::new(VecModel::from(links)),
            }
        })
        .collect();
    (rows, targets)
}

/// Puts `view` in `window`; returns the targets the rows' indices name.
pub fn apply_popup_view(window: &FleetPopupWindow, view: &PopupView) -> Vec<PopupTarget> {
    let (rows, targets) = slint_rows(view);
    window.set_capacity_widest_label(view.widest_capacity_label().into());
    window.set_rows(ModelRc::new(VecModel::from(rows)));
    targets
}

/// The geometry the view model draws at, from the window's style global
/// (the one source of the popup's visual constants).
pub fn popup_metrics(window: &FleetPopupWindow) -> PopupMetrics {
    let style = window.global::<FleetPopupStyle>();
    PopupMetrics {
        plot_width: style.get_plot_width(),
        plot_height: style.get_plot_height(),
        plot_dash: (style.get_plot_dash(), style.get_plot_dash_gap()),
        plot_tick: style.get_plot_tick(),
        plot_headroom: f64::from(style.get_plot_headroom()),
        burn_target_headroom: f64::from(style.get_burn_target_headroom()),
        capacity_headroom: f64::from(style.get_capacity_headroom()),
    }
}

/// The window's width in logical pixels (`FleetPopupStyle.width`).
pub fn popup_width(window: &FleetPopupWindow) -> f32 {
    window.global::<FleetPopupStyle>().get_width()
}

type TargetHandler = Rc<dyn Fn(PopupTarget)>;

struct Inner {
    keep: Duration,
    window: RefCell<Option<FleetPopupWindow>>,
    /// Destroys the window `keep` after it was hidden.
    destroy_timer: slint::Timer,
    targets: RefCell<Vec<PopupTarget>>,
    handler: RefCell<Option<TargetHandler>>,
    theme: RefCell<Option<String>>,
    visible: Cell<bool>,
    /// Runs for [`POPUP_REOPEN_GUARD`] after focus loss closed the popup.
    reopen_guard: slint::Timer,
}

impl Inner {
    fn hide(self: &Rc<Self>) {
        if let Some(window) = self.window.borrow().as_ref() {
            // A hide of a window that is not shown is not an error worth
            // reporting: the popup is closed either way.
            let _ = window.hide();
        }
        self.visible.set(false);
        let weak = Rc::downgrade(self);
        self.destroy_timer.start(slint::TimerMode::SingleShot, self.keep, move || {
            if let Some(inner) = weak.upgrade() {
                if !inner.visible.get() {
                    // Dropping the last handle destroys the component.
                    let window = inner.window.borrow_mut().take();
                    drop(window);
                }
            }
        });
    }

    /// The window was deactivated (Fleet-Popup.md § Opening and closing:
    /// focus loss closes the popup).
    fn focus_lost(self: &Rc<Self>) {
        if !self.visible.get() {
            return;
        }
        self.hide();
        self.reopen_guard.start(slint::TimerMode::SingleShot, POPUP_REOPEN_GUARD, || {});
    }

    fn activate(self: &Rc<Self>, index: i32) {
        let target =
            usize::try_from(index).ok().and_then(|i| self.targets.borrow().get(i).cloned());
        let Some(target) = target else {
            return;
        };
        let handler = self.handler.borrow().clone();
        if let Some(handler) = handler {
            handler(target);
        }
        // Fleet-Popup.md § Opening and closing: choosing an action closes
        // the popup after the action has started.
        self.hide();
    }

    fn create_window(self: &Rc<Self>) -> anyhow::Result<FleetPopupWindow> {
        let window = FleetPopupWindow::new().context("creating the Fleet popup window")?;
        let weak: Weak<Inner> = Rc::downgrade(self);
        window.on_activate({
            let weak = weak.clone();
            move |index| {
                if let Some(inner) = weak.upgrade() {
                    inner.activate(index);
                }
            }
        });
        window.on_close_requested({
            let weak = weak.clone();
            move || {
                if let Some(inner) = weak.upgrade() {
                    inner.hide();
                }
            }
        });
        // Whichever control has the focus reports the deactivation
        // (ui/common.slint, `WindowFocus`).
        window.global::<WindowFocus>().on_deactivated({
            let weak = weak.clone();
            move || {
                if let Some(inner) = weak.upgrade() {
                    inner.focus_lost();
                }
            }
        });
        window.window().on_close_requested(move || {
            if let Some(inner) = weak.upgrade() {
                inner.hide();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        Ok(window)
    }
}

/// The popup window's lifetime: created on the first open, kept while hidden
/// for the keep time, then destroyed and created again on the next open.
pub struct FleetPopupController {
    inner: Rc<Inner>,
}

impl FleetPopupController {
    pub fn new(keep: Duration) -> Self {
        Self {
            inner: Rc::new(Inner {
                keep,
                window: RefCell::new(None),
                destroy_timer: slint::Timer::default(),
                targets: RefCell::new(Vec::new()),
                handler: RefCell::new(None),
                theme: RefCell::new(None),
                visible: Cell::new(false),
                reopen_guard: slint::Timer::default(),
            }),
        }
    }

    /// `Some("dark")`/`Some("light")` forces a theme; `None` follows the
    /// system's.
    pub fn set_theme(&self, theme: Option<&str>) {
        *self.inner.theme.borrow_mut() = theme.map(str::to_owned);
        if let Some(window) = self.inner.window.borrow().as_ref() {
            window.global::<Theme>().set_override(theme.unwrap_or_default().into());
        }
    }

    /// Called with each chosen control's target.
    pub fn on_target(&self, handler: impl Fn(PopupTarget) + 'static) {
        *self.inner.handler.borrow_mut() = Some(Rc::new(handler));
    }

    /// Shows the popup for `input`, creating its window when there is none.
    pub fn open(&self, input: &PopupInput) -> anyhow::Result<()> {
        self.inner.destroy_timer.stop();
        let existing = self.inner.window.borrow().as_ref().map(|w| w.clone_strong());
        let window = match existing {
            Some(window) => window,
            None => {
                let window = self.inner.create_window()?;
                *self.inner.window.borrow_mut() = Some(window.clone_strong());
                window
            }
        };
        let theme = self.inner.theme.borrow().clone().unwrap_or_default();
        window.global::<Theme>().set_override(theme.into());
        let view = build_popup_view(input, &popup_metrics(&window));
        *self.inner.targets.borrow_mut() = apply_popup_view(&window, &view);
        window.window().set_size(slint::LogicalSize::new(
            popup_width(&window),
            window.get_popup_height(),
        ));
        window.show().context("showing the Fleet popup")?;
        window.invoke_focus_start();
        self.inner.visible.set(true);
        Ok(())
    }

    /// Shows the popup for `input` placed by `anchor` (Fleet-Popup.md §
    /// Window), creating its window when there is none.
    pub fn open_anchored(&self, input: &PopupInput, anchor: &TrayAnchor) -> anyhow::Result<()> {
        use slint::winit_030::WinitWindowAccessor;

        self.open(input)?;
        let Some(window) = self.inner.window.borrow().as_ref().map(|w| w.clone_strong()) else {
            return Ok(());
        };
        if window.window().has_winit_window() {
            place_popup(&window, anchor);
            return Ok(());
        }
        // A window shown for the first time gets its winit window on the
        // event loop's next turn (Slint registers it and creates it then),
        // and the monitors are only known through it: the popup is placed
        // as soon as it exists. The future resolves at once with an error
        // for a window winit does not back (Slint's testing backend).
        let anchor = *anchor;
        let placed = slint::spawn_local(async move {
            if window.window().winit_window().await.is_ok() {
                place_popup(&window, &anchor);
            }
        });
        match placed {
            Ok(_) => Ok(()),
            // No event loop runs (the testing backend without one): there is
            // no screen to place the popup on.
            Err(slint::EventLoopError::NoEventLoopProvider) => Ok(()),
            Err(err) => Err(err).context("placing the Fleet popup"),
        }
    }

    /// A click on the tray icon or the popup hotkey: opens the popup when it
    /// is closed and closes it when it is open (Fleet-Popup.md § Opening and
    /// closing). Returns whether the popup is open afterwards.
    pub fn toggle(&self, input: &PopupInput, anchor: &TrayAnchor) -> anyhow::Result<bool> {
        if self.inner.visible.get() {
            self.inner.hide();
            return Ok(false);
        }
        if self.inner.reopen_guard.running() {
            // The click that took the focus away: it closed the popup.
            self.inner.reopen_guard.stop();
            return Ok(false);
        }
        self.open_anchored(input, anchor)?;
        Ok(true)
    }

    /// Hides the popup; its window is destroyed after the keep time.
    pub fn hide(&self) {
        self.inner.hide();
    }

    pub fn is_created(&self) -> bool {
        self.inner.window.borrow().is_some()
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible.get()
    }

    pub fn window_weak(&self) -> Option<slint::Weak<FleetPopupWindow>> {
        self.inner.window.borrow().as_ref().map(|w| w.as_weak())
    }

    /// The controls' targets, by the index the window reports.
    pub fn targets(&self) -> Vec<PopupTarget> {
        self.inner.targets.borrow().clone()
    }
}

/// What a tray action does to the popup: a click on the icon (or the
/// hotkey) toggles it, "Fleet overview…" opens it. `None` for an action that
/// is not the popup's; otherwise whether the popup is open afterwards.
pub fn apply_tray_popup_action(
    controller: &FleetPopupController,
    action: &crate::tray::TrayAction,
    input: &PopupInput,
) -> Option<anyhow::Result<bool>> {
    use crate::tray::TrayAction;
    match action {
        TrayAction::TogglePopup(anchor) => Some(controller.toggle(input, anchor)),
        TrayAction::OpenPopup(anchor) => {
            Some(controller.open_anchored(input, anchor).map(|()| true))
        }
        _ => None,
    }
}

/// Moves `window` to where `anchor` puts it on the monitors winit reports.
fn place_popup(window: &FleetPopupWindow, anchor: &TrayAnchor) {
    let size = (popup_width(window), window.get_popup_height());
    if let Some(at) = anchor_popup(anchor, &monitor_areas(window.window()), size) {
        window.window().set_position(slint::PhysicalPosition::new(at.x, at.y));
    }
}

/// The monitors as winit reports them, the primary first, each with the
/// work area the platform reports for it (`work_area.rs`); its bounds where
/// the platform reports none or the query fails (with a diagnostic). Empty
/// without a winit window (the testing backend). On Wayland, where a client
/// cannot place its window, the position is ignored anyway.
fn monitor_areas(window: &slint::Window) -> Vec<MonitorArea> {
    use slint::winit_030::WinitWindowAccessor;

    window
        .with_winit_window(|winit_window| {
            let primary = winit_window.primary_monitor();
            let mut monitors: Vec<_> = winit_window.available_monitors().collect();
            monitors.sort_by_key(|monitor| Some(monitor) != primary.as_ref());
            let monitors: Vec<_> = monitors
                .into_iter()
                .map(|monitor| {
                    let position = monitor.position();
                    let size = monitor.size();
                    let bounds = ScreenRect {
                        x: position.x,
                        y: position.y,
                        width: size.width,
                        height: size.height,
                    };
                    (monitor, bounds)
                })
                .collect();
            let work_areas = work_area::work_areas(winit_window, &monitors).unwrap_or_else(|err| {
                crate::write_diagnostic(format_args!(
                    "ah-background: the monitors' work area is unknown ({err:#}); \
                     the Fleet popup is kept inside their bounds"
                ));
                vec![None; monitors.len()]
            });
            monitors
                .iter()
                .zip(work_areas)
                .map(|((monitor, bounds), work_area)| MonitorArea {
                    bounds: *bounds,
                    work_area: work_area.unwrap_or(*bounds),
                    scale: monitor.scale_factor(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn fleet_popup_capture_file_name(
    case: &str,
    width: u32,
    height: u32,
    backend: &str,
    theme: &str,
) -> String {
    format!("fleet-popup-{case}-{width}x{height}-{backend}-{theme}.png")
}

/// `--capture-fleet-popup <DIR>`: every case of the shared fixtures (read
/// from `specs/Fleet-Balance/fixtures` under the current directory, the
/// repository root) in both themes, as the window shows it (at most 560 px
/// tall), and under `DIR/full/` at the content's whole height for review.
pub(crate) fn capture_fleet_popup(output_dir: PathBuf) -> anyhow::Result<()> {
    let full_dir = output_dir.join("full");
    std::fs::create_dir_all(&full_dir)
        .with_context(|| format!("creating {}", full_dir.display()))?;
    let fixtures = reads::fixtures_root(&std::env::current_dir()?);
    let backend = crate::visual_capture_backend_label();
    let controller = FleetPopupController::new(DEFAULT_POPUP_KEEP);
    let mut written = 0;
    for theme in FLEET_POPUP_CAPTURE_THEMES {
        controller.set_theme(Some(theme));
        for case in reads::fleet_popup_case_names() {
            let input = reads::fleet_popup_case(&fixtures, case)
                .with_context(|| format!("reading the {case} fixtures"))?;
            controller.open(&input)?;
            let window =
                controller.window_weak().and_then(|w| w.upgrade()).context("the popup window")?;
            let width = popup_width(&window);
            for (dir, height) in [
                (&output_dir, window.get_popup_height()),
                (&full_dir, window.get_content_height()),
            ] {
                window.window().set_size(slint::LogicalSize::new(width, height));
                window.window().request_redraw();
                let path = dir.join(fleet_popup_capture_file_name(
                    case,
                    width.round() as u32,
                    height.round() as u32,
                    backend,
                    theme,
                ));
                crate::write_window_snapshot(window.window(), &path)?;
                written += 1;
            }
            controller.hide();
        }
    }
    crate::write_diagnostic(format_args!(
        "ah-background capture-fleet-popup: wrote {written} screenshots to {}",
        output_dir.display()
    ));
    Ok(())
}
