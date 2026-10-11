// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 system tray icon rendering and action mapping.

#[cfg(feature = "tray")]
use std::sync::mpsc;

#[cfg(feature = "tray")]
use anyhow::Context;

pub const TRAY_MENU_SHOW_ID: &str = "ah-tier1-show-window";
pub const TRAY_MENU_NEW_TASK_ID: &str = "ah-tier1-new-task";
pub const TRAY_MENU_NEW_CHAT_ID: &str = "ah-tier1-new-chat";
pub const TRAY_MENU_OPEN_APP_ID: &str = "ah-tier1-open-app";
pub const TRAY_MENU_QUIT_ID: &str = "ah-tier1-quit";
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ToggleWindow,
    /// Show the launcher in task mode.
    NewTask,
    /// Show the launcher in web chat mode.
    NewChat,
    /// Open the full Agent Harbor app.
    OpenApp,
    Quit,
}

/// Map platform tray/menu events to launcher actions.
pub fn action_for_tray_input(input: &TrayInput) -> Option<TrayAction> {
    match input {
        TrayInput::IconClick {
            button: TrayMouseButton::Left,
            state: TrayMouseButtonState::Up,
        } => Some(TrayAction::ToggleWindow),
        TrayInput::IconClick { .. } => None,
        TrayInput::MenuItem { id } if id == TRAY_MENU_SHOW_ID => Some(TrayAction::ShowWindow),
        TrayInput::MenuItem { id } if id == TRAY_MENU_NEW_TASK_ID => Some(TrayAction::NewTask),
        TrayInput::MenuItem { id } if id == TRAY_MENU_NEW_CHAT_ID => Some(TrayAction::NewChat),
        TrayInput::MenuItem { id } if id == TRAY_MENU_OPEN_APP_ID => Some(TrayAction::OpenApp),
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

fn render_audio_overlay(rgba: &mut [u8], size: u32, audio_state: TrayAudioState) {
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

#[cfg(all(feature = "tray", target_os = "linux"))]
pub struct SystemTray {
    _thread: std::thread::JoinHandle<()>,
}

#[cfg(all(feature = "tray", not(target_os = "linux")))]
pub struct SystemTray {
    _components: TrayComponents,
}

#[cfg(feature = "tray")]
struct TrayComponents {
    _tray_icon: tray_icon::TrayIcon,
    _menu: tray_icon::menu::Menu,
    _items: Vec<tray_icon::menu::MenuItem>,
}

#[cfg(all(feature = "tray", target_os = "linux"))]
impl SystemTray {
    pub fn install(action_tx: mpsc::Sender<TrayAction>) -> anyhow::Result<Self> {
        Self::install_with_audio_state(action_tx, None)
    }

    pub fn install_with_audio_state(
        action_tx: mpsc::Sender<TrayAction>,
        audio_state_rx: Option<mpsc::Receiver<TrayAudioState>>,
    ) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("ah-tier1-tray-gtk".to_owned())
            .spawn(move || {
                let init_result = gtk::init().map_err(|err| anyhow::anyhow!("{err}"));
                if let Err(err) = init_result {
                    let _ = ready_tx.send(Err(err).context("failed to initialize GTK tray loop"));
                    return;
                }

                let components = match build_tray_components(action_tx, audio_state_rx) {
                    Ok(components) => components,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

                let _ = ready_tx.send(Ok(()));
                gtk::main();
                drop(components);
            })
            .context("failed to spawn Linux GTK tray thread")?;

        ready_rx
            .recv()
            .context("Linux tray thread exited before reporting readiness")??;
        Ok(Self { _thread: thread })
    }
}

#[cfg(all(feature = "tray", not(target_os = "linux")))]
impl SystemTray {
    pub fn install(action_tx: mpsc::Sender<TrayAction>) -> anyhow::Result<Self> {
        Self::install_with_audio_state(action_tx, None)
    }

    /// Must run on the main thread with the event loop running: macOS only
    /// shows status items created after the application has launched.
    pub fn install_with_audio_state(
        action_tx: mpsc::Sender<TrayAction>,
        audio_state_rx: Option<mpsc::Receiver<TrayAudioState>>,
    ) -> anyhow::Result<Self> {
        let components = build_tray_components(action_tx, None)?;
        MAIN_THREAD_TRAY_ICON.with(|slot| {
            *slot.borrow_mut() = Some(components._tray_icon.clone());
        });
        if let Some(audio_state_rx) = audio_state_rx {
            // The icon is main-thread state, and Tier-1 must not wake up
            // periodically while idle, so each state change is forwarded
            // into the event loop as it arrives.
            std::thread::Builder::new()
                .name("ah-tier1-tray-audio".to_owned())
                .spawn(move || {
                    while let Ok(state) = audio_state_rx.recv() {
                        let _ = slint::invoke_from_event_loop(move || {
                            MAIN_THREAD_TRAY_ICON.with(|slot| {
                                if let Some(tray_icon) = slot.borrow().as_ref() {
                                    apply_audio_state_icon(tray_icon, state);
                                }
                            });
                        });
                    }
                })
                .context("failed to spawn tray audio-state forwarder")?;
        }
        Ok(Self {
            _components: components,
        })
    }
}

#[cfg(feature = "tray")]
fn build_tray_components(
    action_tx: mpsc::Sender<TrayAction>,
    audio_state_rx: Option<mpsc::Receiver<TrayAudioState>>,
) -> anyhow::Result<TrayComponents> {
    use tray_icon::{
        MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };

    // TODO(tray-activity): the menu also carries the fleet section and the
    // tray channel's feedback entries (specs/Agent-Harbor-GUI.md, "Tooltip +
    // context menu" and "Fleet scope"), ported from
    // electron-app/src/main/tray.ts.
    let new_task_item = MenuItem::with_id(TRAY_MENU_NEW_TASK_ID, "New Task…", true, None);
    let new_chat_item = MenuItem::with_id(TRAY_MENU_NEW_CHAT_ID, "New Chat…", true, None);
    let open_app_item = MenuItem::with_id(TRAY_MENU_OPEN_APP_ID, "Open Agent Harbor", true, None);
    let quit_item = MenuItem::with_id(TRAY_MENU_QUIT_ID, "Quit Agent Harbor", true, None);
    let menu = Menu::with_items(&[
        &new_task_item,
        &new_chat_item,
        &PredefinedMenuItem::separator(),
        &open_app_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])
    .context("failed to build ah-tier1 tray menu")?;
    let icon = tray_icon_for_audio_state(TrayAudioState::Idle)?;

    // The menu bar convention on macOS is a menu on any click; elsewhere a
    // left click toggles the launcher and a right click opens the menu.
    let menu_on_left_click = cfg!(target_os = "macos");
    let builder = TrayIconBuilder::new()
        .with_tooltip("Agent Harbor")
        .with_menu(Box::new(menu.clone()))
        .with_menu_on_left_click(menu_on_left_click)
        .with_menu_on_right_click(true)
        .with_icon(icon)
        .with_icon_as_template(cfg!(target_os = "macos"));
    let tray_id = builder.id().clone();
    let tray_icon = builder.build().context("failed to register ah-tier1 tray icon")?;

    #[cfg(target_os = "linux")]
    if let Some(audio_state_rx) = audio_state_rx {
        let tray_icon_for_audio = tray_icon.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
            while let Ok(state) = audio_state_rx.try_recv() {
                apply_audio_state_icon(&tray_icon_for_audio, state);
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    #[cfg(not(target_os = "linux"))]
    let _ = audio_state_rx;

    let tray_action_tx = action_tx.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if event.id() != &tray_id {
            return;
        }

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
        let input = TrayInput::MenuItem {
            id: event.id().as_ref().to_owned(),
        };
        if let Some(action) = action_for_tray_input(&input) {
            let _ = action_tx.send(action);
        }
    }));

    Ok(TrayComponents {
        _tray_icon: tray_icon,
        _menu: menu,
        _items: vec![new_task_item, new_chat_item, open_app_item, quit_item],
    })
}

/// Idle on macOS is a template image the menu bar tints for light and dark
/// appearance; audio states carry their colored overlay and are not
/// templates.
#[cfg(feature = "tray")]
fn tray_icon_for_audio_state(state: TrayAudioState) -> anyhow::Result<tray_icon::Icon> {
    // TODO(tray-activity): replace with the activity renderer (state color,
    // fill level, breathing animation, agent-count badge, macOS monochrome)
    // from specs/Agent-Harbor-GUI.md "Animated Tray Icon".
    let color = if cfg!(target_os = "macos") && state == TrayAudioState::Idle {
        RgbaColor::BLACK
    } else {
        RgbaColor::IDLE_CALM_GRAY
    };
    let image = render_tray_icon(TRAY_ICON_SIZE, color, state);
    tray_icon::Icon::from_rgba(image.rgba, image.width, image.height)
        .context("failed to create AH constellation tray icon")
}

#[cfg(all(feature = "tray", not(target_os = "linux")))]
thread_local! {
    static MAIN_THREAD_TRAY_ICON: std::cell::RefCell<Option<tray_icon::TrayIcon>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "tray")]
fn apply_audio_state_icon(tray_icon: &tray_icon::TrayIcon, state: TrayAudioState) {
    let Ok(icon) = tray_icon_for_audio_state(state) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let _ = tray_icon.set_icon_with_as_template(Some(icon), state == TrayAudioState::Idle);
    #[cfg(not(target_os = "macos"))]
    let _ = tray_icon.set_icon(Some(icon));
}
