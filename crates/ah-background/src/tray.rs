// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 system tray icon rendering and action mapping.

#[cfg(feature = "tray")]
use std::sync::mpsc;

use crate::{
    shortcuts::ShortcutFailure,
    tray_activity::{
        FleetMenuRow, RenderOptions, TrayActivity, TrayAnimator, TraySettings, fleet_menu_section,
    },
    tray_feedback::{FeedbackEntry, FeedbackMenuRow, feedback_menu_section},
};

#[cfg(feature = "tray")]
use anyhow::Context;

pub const TRAY_MENU_NEW_TASK_ID: &str = "ah-background-new-task";
pub const TRAY_MENU_NEW_CHAT_ID: &str = "ah-background-new-chat";
pub const TRAY_MENU_OPEN_APP_ID: &str = "ah-background-open-app";
/// "Account limits": the app's account limits dashboard
/// (specs/Account-Limits-Dashboard.md § Electron app, AL21).
pub const TRAY_MENU_ACCOUNT_LIMITS_ID: &str = "ah-background-account-limits";
pub const TRAY_MENU_QUIT_ID: &str = "ah-background-quit";
pub const TRAY_MENU_ALWAYS_ON_ID: &str = "ah-background-always-on-voice";
/// Menu ids of rows that open a link: this prefix plus the URL.
pub const TRAY_MENU_OPEN_LINK_PREFIX: &str = "ah-background-open-link:";
/// Menu ids of fleet machine rows: this prefix plus the device name.
pub const TRAY_MENU_FLEET_PREFIX: &str = "ah-background-fleet:";
pub const TRAY_ICON_SIZE: u32 = 22;

const AH_DOT_RADIUS_RATIO: f64 = 23.5 / 130.5;
const AH_CONSTELLATION_DOTS: &[(f64, f64)] = &[
    (0.0, -0.82),
    (-0.406, -0.406),
    (0.0, -0.406),
    (0.406, -0.406),
    (-0.82, 0.0),
    (-0.406, 0.0),
    (0.0, 0.0),
    (0.406, 0.0),
    (0.82, 0.0),
    (-0.406, 0.406),
    (0.0, 0.406),
    (0.406, 0.406),
    (0.0, 0.82),
];

/// RGBA tray icon data suitable for `tray-icon::Icon::from_rgba`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayIconImage {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    /// Template-image ink for the macOS menu bar, which retints it.
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0xff,
    };

    pub const WHITE: Self = Self {
        r: 0xff,
        g: 0xff,
        b: 0xff,
        a: 0xff,
    };

    pub const IDLE_CALM_GRAY: Self = Self {
        r: 0x9c,
        g: 0xa3,
        b: 0xaf,
        a: 0xff,
    };

    pub const AUDIO_TEAL: Self = Self {
        r: 0x22,
        g: 0xd3,
        b: 0xee,
        a: 0xee,
    };

    pub const AUDIO_BLUE: Self = Self {
        r: 0x60,
        g: 0xa5,
        b: 0xfa,
        a: 0xee,
    };

    pub const AUDIO_AMBER: Self = Self {
        r: 0xf5,
        g: 0xb8,
        b: 0x42,
        a: 0xee,
    };

    pub const AUDIO_GREEN: Self = Self {
        r: 0x34,
        g: 0xd3,
        b: 0x99,
        a: 0xee,
    };

    pub const AUDIO_RED: Self = Self {
        r: 0xfb,
        g: 0x71,
        b: 0x85,
        a: 0xee,
    };
}

/// Model-backed audio state rendered as an additive tray overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAudioState {
    Idle,
    ListeningEnabled,
    Capturing,
    Processing,
    Transmitting,
    Sent,
    Cancelled,
    Failed,
}

impl TrayAudioState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::ListeningEnabled => "listening enabled",
            Self::Capturing => "capturing audio",
            Self::Processing => "processing audio",
            Self::Transmitting => "transmitting audio",
            Self::Sent => "audio sent",
            Self::Cancelled => "audio cancelled",
            Self::Failed => "audio failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMouseButtonState {
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayInput {
    IconClick {
        button: TrayMouseButton,
        state: TrayMouseButtonState,
    },
    MenuItem {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    /// Toggle the launcher window (a primary click on the icon).
    ToggleWindow,
    /// Show the launcher in task mode.
    NewTask,
    /// Show the launcher in web chat mode.
    NewChat,
    /// Open the full Agent Harbor app.
    OpenApp,
    /// Open the app on its account limits dashboard.
    OpenAccountLimits,
    /// Open a link from the menu (a feedback request's page).
    OpenLink(String),
    /// Turn always-on listening for the leader phrase on or off.
    ToggleAlwaysOnListening,
    Quit,
}

/// Whether the primary click opens the menu. The menu bar convention on
/// macOS is a menu on any click; elsewhere a primary click toggles the
/// launcher and the secondary click opens the menu.
pub const fn menu_opens_on_left_click() -> bool {
    cfg!(target_os = "macos")
}

/// Map platform tray/menu events to launcher actions.
pub fn action_for_tray_input(input: &TrayInput) -> Option<TrayAction> {
    match input {
        TrayInput::IconClick {
            button: TrayMouseButton::Left,
            state: TrayMouseButtonState::Up,
        } => Some(TrayAction::ToggleWindow),
        TrayInput::IconClick { .. } => None,
        TrayInput::MenuItem { id } if id == TRAY_MENU_NEW_TASK_ID => Some(TrayAction::NewTask),
        TrayInput::MenuItem { id } if id == TRAY_MENU_NEW_CHAT_ID => Some(TrayAction::NewChat),
        TrayInput::MenuItem { id } if id == TRAY_MENU_OPEN_APP_ID => Some(TrayAction::OpenApp),
        TrayInput::MenuItem { id } if id == TRAY_MENU_ACCOUNT_LIMITS_ID => {
            Some(TrayAction::OpenAccountLimits)
        }
        TrayInput::MenuItem { id } if id.starts_with(TRAY_MENU_OPEN_LINK_PREFIX) => Some(
            TrayAction::OpenLink(id[TRAY_MENU_OPEN_LINK_PREFIX.len()..].to_owned()),
        ),
        // A machine row opens the app; the tray never administers a fleet.
        TrayInput::MenuItem { id } if id.starts_with(TRAY_MENU_FLEET_PREFIX) => {
            Some(TrayAction::OpenApp)
        }
        TrayInput::MenuItem { id } if id == TRAY_MENU_ALWAYS_ON_ID => {
            Some(TrayAction::ToggleAlwaysOnListening)
        }
        TrayInput::MenuItem { id } if id == TRAY_MENU_QUIT_ID => Some(TrayAction::Quit),
        TrayInput::MenuItem { .. } => None,
    }
}

/// Render the static AH constellation tray icon described by
/// `specs/Agent-Harbor-GUI.md`, section "Icon shape: the AH constellation".
pub fn render_constellation_icon(size: u32, color: RgbaColor) -> TrayIconImage {
    render_tray_icon(size, color, TrayAudioState::Idle)
}

/// Render the AH constellation with an optional additive audio overlay.
pub fn render_tray_icon(size: u32, color: RgbaColor, audio_state: TrayAudioState) -> TrayIconImage {
    let mut rgba = vec![0; (size * size * 4) as usize];
    if size == 0 {
        return TrayIconImage {
            rgba,
            width: size,
            height: size,
        };
    }

    let padding = 1.0;
    let half_extent = size as f64 / 2.0 - padding;
    let dot_radius = AH_DOT_RADIUS_RATIO * half_extent;
    let center = size as f64 / 2.0;

    for y in 0..size {
        for x in 0..size {
            let pixel_x = x as f64 + 0.5;
            let pixel_y = y as f64 + 0.5;
            let mut alpha = 0.0_f64;
            for (dot_x, dot_y) in AH_CONSTELLATION_DOTS {
                let center_x = center + dot_x * half_extent;
                let center_y = center + dot_y * half_extent;
                let distance = ((pixel_x - center_x).powi(2) + (pixel_y - center_y).powi(2)).sqrt();
                let coverage = (dot_radius + 0.5 - distance).clamp(0.0, 1.0);
                alpha = alpha.max(coverage);
            }

            if alpha <= 0.0 {
                continue;
            }

            let offset = ((y * size + x) * 4) as usize;
            rgba[offset] = color.r;
            rgba[offset + 1] = color.g;
            rgba[offset + 2] = color.b;
            rgba[offset + 3] = (f64::from(color.a) * alpha).round() as u8;
        }
    }

    render_audio_overlay(&mut rgba, size, audio_state);

    TrayIconImage {
        rgba,
        width: size,
        height: size,
    }
}

pub(crate) fn render_audio_overlay(rgba: &mut [u8], size: u32, audio_state: TrayAudioState) {
    match audio_state {
        TrayAudioState::Idle => {}
        TrayAudioState::ListeningEnabled => {
            draw_ring(rgba, size, 0.72, 0.72, 0.20, RgbaColor::AUDIO_BLUE, 0.55);
        }
        TrayAudioState::Capturing => {
            draw_ring(rgba, size, 0.72, 0.72, 0.25, RgbaColor::AUDIO_TEAL, 0.70);
            draw_vertical_bar(rgba, size, 0.68, 0.48, 0.83, RgbaColor::AUDIO_TEAL);
            draw_vertical_bar(rgba, size, 0.78, 0.42, 0.83, RgbaColor::AUDIO_TEAL);
        }
        TrayAudioState::Processing => {
            draw_ring(rgba, size, 0.72, 0.72, 0.25, RgbaColor::AUDIO_AMBER, 0.75);
            draw_dot(rgba, size, 0.72, 0.72, 0.07, RgbaColor::AUDIO_AMBER);
        }
        TrayAudioState::Transmitting => {
            draw_ring(rgba, size, 0.72, 0.72, 0.24, RgbaColor::AUDIO_BLUE, 0.65);
            draw_diagonal(rgba, size, 0.56, 0.82, 0.86, 0.52, RgbaColor::AUDIO_BLUE);
        }
        TrayAudioState::Sent => {
            draw_dot(rgba, size, 0.74, 0.74, 0.18, RgbaColor::AUDIO_GREEN);
            draw_diagonal(
                rgba,
                size,
                0.66,
                0.74,
                0.72,
                0.81,
                RgbaColor::IDLE_CALM_GRAY,
            );
            draw_diagonal(
                rgba,
                size,
                0.72,
                0.81,
                0.86,
                0.62,
                RgbaColor::IDLE_CALM_GRAY,
            );
        }
        TrayAudioState::Cancelled => {
            draw_dot(rgba, size, 0.74, 0.74, 0.18, RgbaColor::AUDIO_AMBER);
            draw_diagonal(
                rgba,
                size,
                0.64,
                0.64,
                0.84,
                0.84,
                RgbaColor::IDLE_CALM_GRAY,
            );
            draw_diagonal(
                rgba,
                size,
                0.84,
                0.64,
                0.64,
                0.84,
                RgbaColor::IDLE_CALM_GRAY,
            );
        }
        TrayAudioState::Failed => {
            draw_dot(rgba, size, 0.74, 0.74, 0.18, RgbaColor::AUDIO_RED);
            draw_diagonal(
                rgba,
                size,
                0.64,
                0.64,
                0.84,
                0.84,
                RgbaColor::IDLE_CALM_GRAY,
            );
            draw_diagonal(
                rgba,
                size,
                0.84,
                0.64,
                0.64,
                0.84,
                RgbaColor::IDLE_CALM_GRAY,
            );
        }
    }
}

fn draw_dot(rgba: &mut [u8], size: u32, cx: f64, cy: f64, radius: f64, color: RgbaColor) {
    let center_x = cx * f64::from(size);
    let center_y = cy * f64::from(size);
    let radius = radius * f64::from(size);
    for y in 0..size {
        for x in 0..size {
            let distance =
                ((x as f64 + 0.5 - center_x).powi(2) + (y as f64 + 0.5 - center_y).powi(2)).sqrt();
            let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_pixel(rgba, size, x, y, color, coverage);
            }
        }
    }
}

fn draw_ring(
    rgba: &mut [u8],
    size: u32,
    cx: f64,
    cy: f64,
    radius: f64,
    color: RgbaColor,
    opacity: f64,
) {
    let center_x = cx * f64::from(size);
    let center_y = cy * f64::from(size);
    let radius = radius * f64::from(size);
    let stroke = (f64::from(size) * 0.07).max(1.0);
    for y in 0..size {
        for x in 0..size {
            let distance =
                ((x as f64 + 0.5 - center_x).powi(2) + (y as f64 + 0.5 - center_y).powi(2)).sqrt();
            let edge_distance = (distance - radius).abs();
            let coverage = (stroke + 0.5 - edge_distance).clamp(0.0, 1.0) * opacity;
            if coverage > 0.0 {
                blend_pixel(rgba, size, x, y, color, coverage);
            }
        }
    }
}

fn draw_vertical_bar(
    rgba: &mut [u8],
    size: u32,
    x_ratio: f64,
    y1_ratio: f64,
    y2_ratio: f64,
    color: RgbaColor,
) {
    let x = x_ratio * f64::from(size);
    let y1 = y1_ratio * f64::from(size);
    let y2 = y2_ratio * f64::from(size);
    for y in 0..size {
        for px in 0..size {
            let dx = (px as f64 + 0.5 - x).abs();
            let inside_y = y as f64 + 0.5 >= y1 && y as f64 + 0.5 <= y2;
            if inside_y && dx <= 1.0 {
                blend_pixel(rgba, size, px, y, color, 0.95);
            }
        }
    }
}

fn draw_diagonal(
    rgba: &mut [u8],
    size: u32,
    x1_ratio: f64,
    y1_ratio: f64,
    x2_ratio: f64,
    y2_ratio: f64,
    color: RgbaColor,
) {
    let x1 = x1_ratio * f64::from(size);
    let y1 = y1_ratio * f64::from(size);
    let x2 = x2_ratio * f64::from(size);
    let y2 = y2_ratio * f64::from(size);
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f64::EPSILON {
        return;
    }

    for y in 0..size {
        for x in 0..size {
            let px = x as f64 + 0.5;
            let py = y as f64 + 0.5;
            let t = (((px - x1) * dx + (py - y1) * dy) / len_sq).clamp(0.0, 1.0);
            let closest_x = x1 + t * dx;
            let closest_y = y1 + t * dy;
            let distance = ((px - closest_x).powi(2) + (py - closest_y).powi(2)).sqrt();
            let coverage = (1.25 - distance).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_pixel(rgba, size, x, y, color, coverage);
            }
        }
    }
}

fn blend_pixel(rgba: &mut [u8], size: u32, x: u32, y: u32, color: RgbaColor, coverage: f64) {
    let offset = ((y * size + x) * 4) as usize;
    let src_alpha = (f64::from(color.a) / 255.0 * coverage).clamp(0.0, 1.0);
    if src_alpha <= 0.0 {
        return;
    }
    let dst_alpha = f64::from(rgba[offset + 3]) / 255.0;
    let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);
    if out_alpha <= 0.0 {
        return;
    }

    for channel in 0..3 {
        let src = match channel {
            0 => color.r,
            1 => color.g,
            _ => color.b,
        } as f64
            / 255.0;
        let dst = f64::from(rgba[offset + channel]) / 255.0;
        let out = (src * src_alpha + dst * dst_alpha * (1.0 - src_alpha)) / out_alpha;
        rgba[offset + channel] = (out * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    rgba[offset + 3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Something the tray should reflect.
#[derive(Debug, Clone, PartialEq)]
pub enum TrayUpdate {
    Audio(TrayAudioState),
    /// A daemon activity snapshot; `None` when the daemon is asleep or the
    /// feed dropped, which brings back the static icon.
    Activity(Option<TrayActivity>),
    /// The system switched between light and dark appearance.
    DarkAppearance(bool),
    /// The tray channel's current feedback requests.
    Feedback(Vec<FeedbackEntry>),
    /// Always-on listening was switched on or off.
    Listening(ListeningMenu),
    /// Global shortcuts that could not be registered; the menu lists each
    /// as a disabled item with its reason.
    ShortcutFailures(Vec<ShortcutFailure>),
}

/// The menu's always-on listening switch. Being checked in the menu is half
/// of what makes an open microphone visible (specs/Slint-Tier1-Launcher-PRD.md
/// "Always-On Leader Keyword"); the icon's listening overlay is the other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListeningMenu {
    pub enabled: bool,
    /// The leader phrase, e.g. `Harbor, please`.
    pub phrase: String,
    /// Pinned by system configuration, so the switch cannot change it.
    pub managed: bool,
}

impl ListeningMenu {
    pub fn label(&self) -> String {
        let phrase = self.phrase.as_str();
        let msg = if self.managed {
            crate::l10n::msg::launcher::tray_listen_for_managed(phrase)
        } else {
            crate::l10n::msg::launcher::tray_listen_for(phrase)
        };
        crate::l10n::tr(&msg)
    }
}

/// The parts of the tray menu that follow the daemon: feedback requests,
/// then the fleet's machines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayMenuSections {
    pub feedback: Vec<FeedbackMenuRow>,
    pub fleet: Vec<FleetMenuRow>,
    /// Shown once the listener's state is known.
    pub listening: Option<ListeningMenu>,
    /// Shortcuts that are not registered, listed as disabled items.
    pub shortcut_failures: Vec<ShortcutFailure>,
}

/// What the tray shows, as a function of its inputs and the clock.
#[derive(Debug, Clone)]
pub struct TrayModel {
    audio: TrayAudioState,
    animator: TrayAnimator,
    dark: bool,
    icon_size: u32,
    feedback: Vec<FeedbackEntry>,
    settings: TraySettings,
    listening: Option<ListeningMenu>,
    shortcut_failures: Vec<ShortcutFailure>,
}

/// One frame for the platform tray.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayRender {
    pub image: TrayIconImage,
    /// A macOS template image, which the menu bar tints itself.
    pub template: bool,
    pub tooltip: String,
    pub next_frame_in: Option<std::time::Duration>,
}

impl TrayModel {
    pub fn new(dark: bool, settings: TraySettings) -> Self {
        Self {
            audio: TrayAudioState::Idle,
            animator: TrayAnimator::new(settings.animation_enabled),
            settings,
            listening: None,
            shortcut_failures: Vec::new(),
            dark,
            // macOS draws status items at 18pt; 44px keeps them sharp on
            // Retina. Other trays take the spec's native 22px.
            icon_size: if cfg!(target_os = "macos") {
                44
            } else {
                TRAY_ICON_SIZE
            },
            feedback: Vec::new(),
        }
    }

    pub fn menu_sections(&self) -> TrayMenuSections {
        TrayMenuSections {
            feedback: feedback_menu_section(&self.feedback),
            fleet: self.animator.activity().map(fleet_menu_section).unwrap_or_default(),
            listening: self.listening.clone(),
            shortcut_failures: self.shortcut_failures.clone(),
        }
    }

    pub fn apply(&mut self, update: TrayUpdate, now_ms: u64) {
        match update {
            TrayUpdate::Audio(state) => self.audio = state,
            TrayUpdate::Activity(activity) => {
                let activity = activity.map(|activity| self.settings.apply_to(activity));
                self.animator.set_activity(activity, now_ms);
            }
            TrayUpdate::DarkAppearance(dark) => self.dark = dark,
            TrayUpdate::Feedback(entries) => self.feedback = entries,
            TrayUpdate::Listening(listening) => self.listening = Some(listening),
            TrayUpdate::ShortcutFailures(failures) => self.shortcut_failures = failures,
        }
    }

    pub fn render(&mut self, now_ms: u64) -> TrayRender {
        let size = self.icon_size;
        // macOS menu bar items are monochrome; the badge keeps its color.
        let monochrome = cfg!(target_os = "macos").then(|| {
            if self.dark {
                RgbaColor::WHITE
            } else {
                RgbaColor::BLACK
            }
        });
        let options = RenderOptions {
            size,
            phase: 0.0,
            monochrome,
        };
        if let Some(frame) = self.animator.frame(now_ms, options) {
            let mut image = frame.image;
            render_audio_overlay(&mut image.rgba, size, self.audio);
            return TrayRender {
                image,
                template: false,
                tooltip: frame.tooltip,
                next_frame_in: frame.next_frame_in,
            };
        }
        // No activity feed (the daemon is asleep): the static constellation,
        // a template on macOS while no audio overlay needs its colors.
        let template = cfg!(target_os = "macos") && self.audio == TrayAudioState::Idle;
        let color = if template {
            RgbaColor::BLACK
        } else {
            RgbaColor::IDLE_CALM_GRAY
        };
        TrayRender {
            image: render_tray_icon(size, color, self.audio),
            template,
            tooltip: "Agent Harbor".to_owned(),
            next_frame_in: None,
        }
    }
}

/// Unix milliseconds, the clock the activity classifier grades idle with.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

#[cfg(all(feature = "tray", target_os = "linux"))]
pub struct SystemTray {
    _thread: std::thread::JoinHandle<()>,
}

/// The tray itself lives in main-thread state; this marks it installed.
#[cfg(all(feature = "tray", not(target_os = "linux")))]
pub struct SystemTray {
    _private: (),
}

#[cfg(feature = "tray")]
struct TrayComponents {
    tray_icon: tray_icon::TrayIcon,
    _menu: tray_icon::menu::Menu,
    _items: Vec<Box<dyn tray_icon::menu::IsMenuItem>>,
    sections: TrayMenuSections,
}

#[cfg(feature = "tray")]
fn show_render(tray_icon: &tray_icon::TrayIcon, render: &TrayRender) {
    let Ok(icon) = tray_icon::Icon::from_rgba(
        render.image.rgba.clone(),
        render.image.width,
        render.image.height,
    ) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let _ = tray_icon.set_icon_with_as_template(Some(icon), render.template);
    #[cfg(not(target_os = "macos"))]
    let _ = tray_icon.set_icon(Some(icon));
    let _ = tray_icon.set_tooltip(Some(render.tooltip.as_str()));
}

#[cfg(all(feature = "tray", target_os = "linux"))]
impl SystemTray {
    /// The tray runs its own GTK loop on a dedicated thread.
    pub fn install(
        action_tx: mpsc::Sender<TrayAction>,
        updates_rx: Option<mpsc::Receiver<TrayUpdate>>,
        dark: bool,
        settings: TraySettings,
        activity: crate::self_relaunch::ActivityTracker,
    ) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("ah-background-tray-gtk".to_owned())
            .spawn(move || {
                let init_result = gtk::init().map_err(|err| anyhow::anyhow!("{err}"));
                if let Err(err) = init_result {
                    let _ = ready_tx.send(Err(err).context("failed to initialize GTK tray loop"));
                    return;
                }

                let mut model = TrayModel::new(dark, settings);
                let components = match build_tray_components(
                    action_tx,
                    &model.render(unix_now_ms()),
                    activity,
                ) {
                    Ok(components) => components,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                GTK_TRAY.with(|slot| {
                    *slot.borrow_mut() = Some(GtkTray {
                        components,
                        model,
                        frame_generation: 0,
                    });
                });

                if let Some(updates_rx) = updates_rx {
                    // Updates wake the GTK loop only when they arrive; frames
                    // are scheduled by `redraw_gtk_tray` while the icon moves.
                    let context = gtk::glib::MainContext::default();
                    let forwarder = std::thread::Builder::new()
                        .name("ah-background-tray-updates".to_owned())
                        .spawn(move || {
                            while let Ok(update) = updates_rx.recv() {
                                context.invoke(move || {
                                    GTK_TRAY.with(|slot| {
                                        if let Some(tray) = slot.borrow_mut().as_mut() {
                                            tray.model.apply(update, unix_now_ms());
                                        }
                                    });
                                    redraw_gtk_tray();
                                });
                            }
                        });
                    if let Err(err) = forwarder {
                        let _ = ready_tx
                            .send(Err(err).context("failed to spawn tray update forwarder"));
                        return;
                    }
                }

                let _ = ready_tx.send(Ok(()));
                gtk::main();
                GTK_TRAY.with(|slot| slot.borrow_mut().take());
            })
            .context("failed to spawn Linux GTK tray thread")?;

        ready_rx
            .recv()
            .context("Linux tray thread exited before reporting readiness")??;
        Ok(Self { _thread: thread })
    }
}

#[cfg(all(feature = "tray", target_os = "linux"))]
struct GtkTray {
    components: TrayComponents,
    model: TrayModel,
    /// Bumped on every redraw so a superseded frame timeout does nothing.
    frame_generation: u64,
}

#[cfg(all(feature = "tray", target_os = "linux"))]
thread_local! {
    static GTK_TRAY: std::cell::RefCell<Option<GtkTray>> = const { std::cell::RefCell::new(None) };
}

/// Draw the current frame and schedule the next one on the GTK loop, which
/// stays asleep while the icon is static.
#[cfg(all(feature = "tray", target_os = "linux"))]
fn redraw_gtk_tray() {
    GTK_TRAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(tray) = slot.as_mut() else {
            return;
        };
        let render = tray.model.render(unix_now_ms());
        show_render(&tray.components.tray_icon, &render);
        refresh_tray_menu(&mut tray.components, tray.model.menu_sections());
        tray.frame_generation = tray.frame_generation.wrapping_add(1);
        if let Some(delay) = render.next_frame_in {
            let generation = tray.frame_generation;
            let _ = gtk::glib::timeout_add_local_once(delay, move || {
                let current =
                    GTK_TRAY.with(|slot| slot.borrow().as_ref().map(|tray| tray.frame_generation));
                if current == Some(generation) {
                    redraw_gtk_tray();
                }
            });
        }
    });
}

#[cfg(all(feature = "tray", not(target_os = "linux")))]
struct MainThreadTray {
    components: TrayComponents,
    model: TrayModel,
    timer: slint::Timer,
}

#[cfg(all(feature = "tray", not(target_os = "linux")))]
thread_local! {
    static MAIN_THREAD_TRAY: std::cell::RefCell<Option<MainThreadTray>> =
        const { std::cell::RefCell::new(None) };
}

/// Draw the current frame and schedule the next one. The timer only runs
/// while the icon pulses or idle is about to decay, so a static tray costs
/// no wakeups.
#[cfg(all(feature = "tray", not(target_os = "linux")))]
fn redraw_main_thread_tray() {
    MAIN_THREAD_TRAY.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(tray) = slot.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        if let Some(dark) = menu_bar_is_dark(&tray.components.tray_icon) {
            tray.model.apply(TrayUpdate::DarkAppearance(dark), unix_now_ms());
        }
        let render = tray.model.render(unix_now_ms());
        show_render(&tray.components.tray_icon, &render);
        refresh_tray_menu(&mut tray.components, tray.model.menu_sections());
        match render.next_frame_in {
            Some(delay) => {
                tray.timer.start(slint::TimerMode::SingleShot, delay, redraw_main_thread_tray)
            }
            None => tray.timer.stop(),
        }
    });
}

/// Whether the menu bar holding the status item is dark. That follows the
/// wallpaper as well as the system appearance, so the app-wide light/dark
/// setting is not enough to pick black or white ink.
#[cfg(all(feature = "tray", target_os = "macos"))]
fn menu_bar_is_dark(tray_icon: &tray_icon::TrayIcon) -> Option<bool> {
    use objc::{msg_send, runtime::Object, sel, sel_impl};

    let item = tray_icon.ns_status_item()?;
    let item = (&*item) as *const _ as *mut Object;
    // SAFETY: plain AppKit getters on a live status item, on the main thread.
    unsafe {
        let button: *mut Object = msg_send![item, button];
        if button.is_null() {
            return None;
        }
        let appearance: *mut Object = msg_send![button, effectiveAppearance];
        if appearance.is_null() {
            return None;
        }
        let name: *mut Object = msg_send![appearance, name];
        if name.is_null() {
            return None;
        }
        let utf8: *const std::os::raw::c_char = msg_send![name, UTF8String];
        if utf8.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(utf8).to_string_lossy().contains("Dark"))
    }
}

#[cfg(all(feature = "tray", not(target_os = "linux")))]
impl SystemTray {
    /// Must run on the main thread with the event loop running: macOS only
    /// shows status items created after the application has launched.
    pub fn install(
        action_tx: mpsc::Sender<TrayAction>,
        updates_rx: Option<mpsc::Receiver<TrayUpdate>>,
        dark: bool,
        settings: TraySettings,
        activity: crate::self_relaunch::ActivityTracker,
    ) -> anyhow::Result<Self> {
        let mut model = TrayModel::new(dark, settings);
        let components = build_tray_components(action_tx, &model.render(unix_now_ms()), activity)?;
        MAIN_THREAD_TRAY.with(|slot| {
            *slot.borrow_mut() = Some(MainThreadTray {
                components,
                model,
                timer: slint::Timer::default(),
            });
        });
        if let Some(updates_rx) = updates_rx {
            // The icon is main-thread state, so each update is forwarded into
            // the event loop as it arrives.
            std::thread::Builder::new()
                .name("ah-background-tray-updates".to_owned())
                .spawn(move || {
                    while let Ok(update) = updates_rx.recv() {
                        let _ = slint::invoke_from_event_loop(move || {
                            MAIN_THREAD_TRAY.with(|slot| {
                                if let Some(tray) = slot.borrow_mut().as_mut() {
                                    tray.model.apply(update, unix_now_ms());
                                }
                            });
                            redraw_main_thread_tray();
                        });
                    }
                })
                .context("failed to spawn tray update forwarder")?;
        }
        Ok(Self { _private: () })
    }
}

#[cfg(feature = "tray")]
fn build_tray_components(
    action_tx: mpsc::Sender<TrayAction>,
    initial: &TrayRender,
    activity: crate::self_relaunch::ActivityTracker,
) -> anyhow::Result<TrayComponents> {
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent, menu::MenuEvent,
    };

    let (menu, items) = build_tray_menu(&TrayMenuSections::default())?;
    let icon = Icon::from_rgba(
        initial.image.rgba.clone(),
        initial.image.width,
        initial.image.height,
    )
    .context("failed to create AH constellation tray icon")?;

    // The menu bar convention on macOS is a menu on any click; elsewhere a
    // left click toggles the launcher and a right click opens the menu.
    let menu_on_left_click = menu_opens_on_left_click();
    let builder = TrayIconBuilder::new()
        .with_tooltip(initial.tooltip.as_str())
        .with_menu(Box::new(menu.clone()))
        .with_menu_on_left_click(menu_on_left_click)
        .with_menu_on_right_click(true)
        .with_icon(icon)
        .with_icon_as_template(initial.template);
    let tray_id = builder.id().clone();
    let tray_icon = builder.build().context("failed to register ah-background tray icon")?;

    let tray_action_tx = action_tx.clone();
    let menu_activity = activity.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if event.id() != &tray_id {
            return;
        }
        // Any use of the icon (a click that opens the menu produces no
        // action) holds off the self-relaunch for its quiet period.
        activity.note_tray_interaction(unix_now_ms());

        let TrayIconEvent::Click {
            button,
            button_state,
            ..
        } = event
        else {
            return;
        };

        let input = TrayInput::IconClick {
            button: match button {
                MouseButton::Left => TrayMouseButton::Left,
                MouseButton::Right => TrayMouseButton::Right,
                MouseButton::Middle => TrayMouseButton::Middle,
            },
            state: match button_state {
                MouseButtonState::Up => TrayMouseButtonState::Up,
                MouseButtonState::Down => TrayMouseButtonState::Down,
            },
        };
        if let Some(action) = action_for_tray_input(&input) {
            let _ = tray_action_tx.send(action);
        }
    }));

    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        menu_activity.note_tray_interaction(unix_now_ms());
        let input = TrayInput::MenuItem {
            id: event.id().as_ref().to_owned(),
        };
        if let Some(action) = action_for_tray_input(&input) {
            let _ = action_tx.send(action);
        }
    }));

    Ok(TrayComponents {
        tray_icon,
        _menu: menu,
        _items: items,
        sections: TrayMenuSections::default(),
    })
}

/// One entry of the tray menu, as data: what [`build_tray_menu`] turns into
/// native items, and what tests read without a display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Separator,
    Item {
        /// Empty for headings and disclaimer lines, which map to no action.
        id: String,
        label: String,
        enabled: bool,
        /// `Some` for a check item.
        checked: Option<bool>,
    },
}

/// The ids of the menu items whose selection maps to an action
/// ([`action_for_tray_input`]), besides the rows that carry a payload
/// ([`TRAY_MENU_OPEN_LINK_PREFIX`], [`TRAY_MENU_FLEET_PREFIX`]).
pub const TRAY_MENU_ACTION_IDS: &[&str] = &[
    TRAY_MENU_NEW_TASK_ID,
    TRAY_MENU_NEW_CHAT_ID,
    TRAY_MENU_OPEN_APP_ID,
    TRAY_MENU_ACCOUNT_LIMITS_ID,
    TRAY_MENU_QUIT_ID,
    TRAY_MENU_ALWAYS_ON_ID,
];

/// The tray menu: the launcher's entry points, the feedback requests and
/// fleet machines the daemon reports, then the app and Quit (the order of
/// specs/Agent-Harbor-GUI.md "Tooltip + context menu").
pub fn tray_menu_entries(sections: &TrayMenuSections) -> Vec<TrayMenuEntry> {
    use crate::l10n::{msg::launcher, tr};
    let item = |id: &str, label: &str, enabled: bool| TrayMenuEntry::Item {
        id: id.to_owned(),
        label: label.to_owned(),
        enabled,
        checked: None,
    };
    let mut entries = vec![
        item(TRAY_MENU_NEW_TASK_ID, &tr(&launcher::tray_new_task()), true),
        item(TRAY_MENU_NEW_CHAT_ID, &tr(&launcher::tray_new_chat()), true),
    ];
    if !sections.shortcut_failures.is_empty() {
        entries.push(TrayMenuEntry::Separator);
        for failure in &sections.shortcut_failures {
            // Disabled and without an id: it explains, it does nothing.
            entries.push(item("", &failure.menu_label(), false));
        }
    }
    if let Some(listening) = &sections.listening {
        entries.push(TrayMenuEntry::Separator);
        entries.push(TrayMenuEntry::Item {
            id: TRAY_MENU_ALWAYS_ON_ID.to_owned(),
            label: listening.label(),
            enabled: !listening.managed,
            checked: Some(listening.enabled),
        });
    }
    if !sections.feedback.is_empty() {
        entries.push(TrayMenuEntry::Separator);
        for row in &sections.feedback {
            let id = match &row.link {
                Some(link) => format!("{TRAY_MENU_OPEN_LINK_PREFIX}{link}"),
                None => String::new(),
            };
            entries.push(item(&id, &row.label, row.enabled));
        }
    }
    if !sections.fleet.is_empty() {
        entries.push(TrayMenuEntry::Separator);
        for row in &sections.fleet {
            let id = match &row.device_name {
                Some(device) => format!("{TRAY_MENU_FLEET_PREFIX}{device}"),
                None => String::new(),
            };
            entries.push(item(&id, &row.label, row.enabled));
        }
    }
    entries.push(TrayMenuEntry::Separator);
    entries.push(item(
        TRAY_MENU_ACCOUNT_LIMITS_ID,
        &tr(&launcher::tray_account_limits()),
        true,
    ));
    entries.push(item(
        TRAY_MENU_OPEN_APP_ID,
        &tr(&launcher::tray_open_app()),
        true,
    ));
    entries.push(TrayMenuEntry::Separator);
    entries.push(item(TRAY_MENU_QUIT_ID, &tr(&launcher::tray_quit()), true));
    entries
}

#[cfg(feature = "tray")]
fn build_tray_menu(
    sections: &TrayMenuSections,
) -> anyhow::Result<(
    tray_icon::menu::Menu,
    Vec<Box<dyn tray_icon::menu::IsMenuItem>>,
)> {
    use tray_icon::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem};

    let menu = Menu::new();
    let mut items: Vec<Box<dyn IsMenuItem>> = Vec::new();
    fn push(
        menu: &Menu,
        items: &mut Vec<Box<dyn IsMenuItem>>,
        item: impl IsMenuItem + 'static,
    ) -> anyhow::Result<()> {
        menu.append(&item).context("failed to build ah-background tray menu")?;
        items.push(Box::new(item));
        Ok(())
    }
    for entry in tray_menu_entries(sections) {
        match entry {
            TrayMenuEntry::Separator => menu
                .append(&PredefinedMenuItem::separator())
                .context("failed to build ah-background tray menu")?,
            TrayMenuEntry::Item {
                id,
                label,
                enabled,
                checked: None,
            } => push(
                &menu,
                &mut items,
                MenuItem::with_id(id, label, enabled, None),
            )?,
            TrayMenuEntry::Item {
                id,
                label,
                enabled,
                checked: Some(checked),
            } => push(
                &menu,
                &mut items,
                CheckMenuItem::with_id(id, label, enabled, checked, None),
            )?,
        }
    }
    Ok((menu, items))
}

/// Rebuild the menu when the daemon-driven sections changed.
#[cfg(feature = "tray")]
fn refresh_tray_menu(components: &mut TrayComponents, sections: TrayMenuSections) {
    if components.sections == sections {
        return;
    }
    match build_tray_menu(&sections) {
        Ok((menu, items)) => {
            components.tray_icon.set_menu(Some(Box::new(menu.clone())));
            components._menu = menu;
            components._items = items;
            components.sections = sections;
        }
        Err(err) => crate::write_diagnostic(format_args!("ah-background tray menu: {err:#}")),
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    #[test]
    fn static_icon_without_activity_and_activity_icon_once_fed() {
        let now = 1_800_000_000_000;
        let mut model = TrayModel::new(false, TraySettings::default());
        let idle = model.render(now);
        assert_eq!(idle.tooltip, "Agent Harbor");
        assert_eq!(idle.next_frame_in, None);
        assert_eq!(idle.template, cfg!(target_os = "macos"));

        model.apply(
            TrayUpdate::Activity(Some(TrayActivity {
                active_agents: 2,
                tokens_per_sec: 10.0,
                target_tokens_per_sec: 100.0,
                ..TrayActivity::default()
            })),
            now,
        );
        let low = model.render(now);
        assert!(!low.template);
        assert!(low.tooltip.contains("2 active"));
        assert!(low.next_frame_in.is_some(), "low pulses");

        model.apply(TrayUpdate::Audio(TrayAudioState::Capturing), now);
        let capturing = model.render(now);
        assert_ne!(
            capturing.image, low.image,
            "audio overlay drawn over activity"
        );

        model.apply(TrayUpdate::Activity(None), now);
        assert_eq!(model.render(now).tooltip, "Agent Harbor");
    }

    #[test]
    fn settings_override_the_target_and_stop_the_animation() {
        let now = 1_800_000_000_000;
        let snapshot = TrayActivity {
            active_agents: 2,
            tokens_per_sec: 10.0,
            target_tokens_per_sec: 0.0,
            ..TrayActivity::default()
        };

        // The daemon sent no target, so the rate is ungraded and calm.
        let mut daemon_target = TrayModel::new(false, TraySettings::default());
        daemon_target.apply(TrayUpdate::Activity(Some(snapshot.clone())), now);
        assert_eq!(daemon_target.render(now).next_frame_in, None);

        // A configured target grades 10 tok/s as far below it, which pulses.
        let configured = TraySettings {
            target_tokens_per_sec: Some(100.0),
            ..TraySettings::default()
        };
        let mut graded = TrayModel::new(false, configured);
        graded.apply(TrayUpdate::Activity(Some(snapshot.clone())), now);
        assert!(graded.render(now).next_frame_in.is_some());

        // With the animation off the same state is drawn once and left.
        let mut still = TrayModel::new(
            false,
            TraySettings {
                animation_enabled: false,
                ..configured
            },
        );
        still.apply(TrayUpdate::Activity(Some(snapshot)), now);
        let frame = still.render(now);
        assert_eq!(frame.next_frame_in, None);
        assert_eq!(frame.tooltip, graded.render(now).tooltip);
    }

    #[test]
    fn menu_sections_follow_feedback_and_fleet_activity() {
        let now = 1_800_000_000_000;
        let mut model = TrayModel::new(false, TraySettings::default());
        assert_eq!(model.menu_sections(), TrayMenuSections::default());

        model.apply(
            TrayUpdate::Feedback(vec![FeedbackEntry {
                feedback_id: "f1".to_owned(),
                question: "Ship it?".to_owned(),
                link: "http://127.0.0.1:3001/tasks/t1".to_owned(),
                missing: vec!["answering in place".to_owned()],
                live: true,
                derived_mockup: false,
            }]),
            now,
        );
        model.apply(
            TrayUpdate::Activity(Some(TrayActivity {
                active_agents: 1,
                tokens_per_sec: 10.0,
                fleet: true,
                executors: vec![crate::tray_activity::ExecutorActivity {
                    device_name: "builder".to_owned(),
                    active_agents: 1,
                    tokens_per_sec: 10.0,
                    online: true,
                }],
                ..TrayActivity::default()
            })),
            now,
        );
        let sections = model.menu_sections();
        assert_eq!(sections.feedback.len(), 2);
        assert_eq!(
            sections.feedback[1].link.as_deref(),
            Some("http://127.0.0.1:3001/tasks/t1")
        );
        assert_eq!(sections.fleet[1].label, "builder — 1 agent");
    }

    #[test]
    fn account_limits_menu_item_maps_to_its_action() {
        let action = |id: &str| action_for_tray_input(&TrayInput::MenuItem { id: id.to_owned() });
        assert_eq!(
            action(TRAY_MENU_ACCOUNT_LIMITS_ID),
            Some(TrayAction::OpenAccountLimits)
        );
        assert_eq!(action(TRAY_MENU_OPEN_APP_ID), Some(TrayAction::OpenApp));
    }

    #[test]
    fn link_and_fleet_menu_rows_map_to_actions() {
        let action = |id: String| action_for_tray_input(&TrayInput::MenuItem { id });
        assert_eq!(
            action(format!(
                "{TRAY_MENU_OPEN_LINK_PREFIX}http://127.0.0.1:3001/tasks/t1"
            )),
            Some(TrayAction::OpenLink(
                "http://127.0.0.1:3001/tasks/t1".to_owned()
            ))
        );
        assert_eq!(
            action(format!("{TRAY_MENU_FLEET_PREFIX}builder")),
            Some(TrayAction::OpenApp)
        );
        assert_eq!(action(String::new()), None);
    }
}
