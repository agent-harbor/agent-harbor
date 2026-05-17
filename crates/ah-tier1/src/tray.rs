// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 system tray icon rendering and action mapping.

#[cfg(feature = "tray")]
use std::sync::mpsc;

#[cfg(feature = "tray")]
use anyhow::Context;

pub const TRAY_MENU_SHOW_ID: &str = "ah-tier1-show-window";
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
    pub const IDLE_CALM_GRAY: Self = Self {
        r: 0x9c,
        g: 0xa3,
        b: 0xaf,
        a: 0xff,
    };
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
        TrayInput::MenuItem { id } if id == TRAY_MENU_QUIT_ID => Some(TrayAction::Quit),
        TrayInput::MenuItem { .. } => None,
    }
}

/// Render the static AH constellation tray icon described by
/// `specs/Public/Agent-Harbor-GUI.md`, section "Icon shape: the AH constellation".
pub fn render_constellation_icon(size: u32, color: RgbaColor) -> TrayIconImage {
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

    TrayIconImage {
        rgba,
        width: size,
        height: size,
    }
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
    _show_item: tray_icon::menu::MenuItem,
    _quit_item: tray_icon::menu::MenuItem,
}

#[cfg(all(feature = "tray", target_os = "linux"))]
impl SystemTray {
    pub fn install(action_tx: mpsc::Sender<TrayAction>) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("ah-tier1-tray-gtk".to_owned())
            .spawn(move || {
                let init_result = gtk::init().map_err(|err| anyhow::anyhow!("{err}"));
                if let Err(err) = init_result {
                    let _ = ready_tx.send(Err(err).context("failed to initialize GTK tray loop"));
                    return;
                }

                let components = match build_tray_components(action_tx) {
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
        Ok(Self {
            _components: build_tray_components(action_tx)?,
        })
    }
}

#[cfg(feature = "tray")]
fn build_tray_components(action_tx: mpsc::Sender<TrayAction>) -> anyhow::Result<TrayComponents> {
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
        menu::{Menu, MenuEvent, MenuItem},
    };

    let show_item = MenuItem::with_id(TRAY_MENU_SHOW_ID, "Show Window", true, None);
    let quit_item = MenuItem::with_id(TRAY_MENU_QUIT_ID, "Quit", true, None);
    let menu = Menu::with_items(&[&show_item, &quit_item])
        .context("failed to build ah-tier1 tray menu")?;
    let image = render_constellation_icon(TRAY_ICON_SIZE, RgbaColor::IDLE_CALM_GRAY);
    let icon = Icon::from_rgba(image.rgba, image.width, image.height)
        .context("failed to create AH constellation tray icon")?;

    let builder = TrayIconBuilder::new()
        .with_tooltip("Agent Harbor")
        .with_menu(Box::new(menu.clone()))
        .with_menu_on_left_click(false)
        .with_menu_on_right_click(true)
        .with_icon(icon);
    let tray_id = builder.id().clone();
    let tray_icon = builder.build().context("failed to register ah-tier1 tray icon")?;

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
        _show_item: show_item,
        _quit_item: quit_item,
    })
}
