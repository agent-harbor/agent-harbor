// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {click,scroll,drag}` — coordinate-based pointer primitives
//! via the W3C WebDriver Actions API.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use anyhow::Result;
use clap::{Args, ValueEnum};

#[cfg(target_os = "linux")]
const INTERACTIVE_APPIUM_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(target_os = "linux")]
const APPIUM_SESSION_CLEANUP_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Click at screen coordinates
#[derive(Args, Clone, Debug)]
pub struct ClickArgs {
    /// X coordinate
    pub x: f64,

    /// Y coordinate
    pub y: f64,

    /// Mouse button to use
    #[arg(long, default_value = "left")]
    pub button: MouseButton,

    /// Modifier keys to hold during click (e.g., "ctrl+shift")
    #[arg(long)]
    pub modifiers: Option<String>,

    /// Target application name
    #[arg(long)]
    pub app: Option<String>,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Appium server endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,

    /// Optional bezier-curve mouse-motion options as a JSON object
    /// (Computer-Use M8.a, Phase D). Example:
    /// `--motion '{"preset":"careful"}'`. See
    /// `ah-domain-types::desktop_cadence::MouseMotionOpts` for the
    /// full schema. When omitted, the runtime jumps the cursor
    /// directly to `(x, y)`.
    #[arg(long)]
    pub motion: Option<String>,
}

/// Scroll at screen coordinates
#[derive(Args, Clone, Debug)]
pub struct ScrollArgs {
    /// X coordinate for scroll origin (defaults to center of screen)
    #[arg(long, default_value = "0")]
    pub x: f64,

    /// Y coordinate for scroll origin (defaults to center of screen)
    #[arg(long, default_value = "0")]
    pub y: f64,

    /// Scroll direction
    #[arg(long)]
    pub direction: ScrollDirection,

    /// Scroll amount in pixels
    #[arg(long, default_value = "120")]
    pub amount: i64,

    /// Target application name
    #[arg(long)]
    pub app: Option<String>,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Appium server endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

/// Drag from one coordinate to another
#[derive(Args, Clone, Debug)]
pub struct DragArgs {
    /// Start coordinates as X,Y (e.g., "100,200")
    #[arg(long)]
    pub from: String,

    /// End coordinates as X,Y (e.g., "300,400")
    #[arg(long)]
    pub to: String,

    /// Target application name
    #[arg(long)]
    pub app: Option<String>,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Appium server endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,

    /// Optional bezier-curve mouse-motion options as a JSON object
    /// (Computer-Use M8.a, Phase D). Example:
    /// `--motion '{"preset":"default"}'`. See
    /// `ah-domain-types::desktop_cadence::MouseMotionOpts` for the
    /// full schema. When omitted, the runtime uses a straight-line
    /// drag.
    #[arg(long)]
    pub motion: Option<String>,
}

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, ValueEnum)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Double,
}

impl MouseButton {
    /// W3C WebDriver button index (0=left, 1=middle, 2=right).
    fn button_id(&self) -> u32 {
        match self {
            MouseButton::Left | MouseButton::Double => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
        }
    }
}

#[derive(Clone, Debug, ValueEnum)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

// ---------------------------------------------------------------------------
// Coordinate parsing
// ---------------------------------------------------------------------------

/// Parse a "X,Y" coordinate string into `(f64, f64)`.
pub(crate) fn parse_coordinate_pair(s: &str) -> Result<(f64, f64)> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 2 {
        anyhow::bail!("Expected coordinate pair as 'X,Y', got '{}'", s);
    }
    let x: f64 = parts[0]
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid X coordinate: '{}'", parts[0].trim()))?;
    let y: f64 = parts[1]
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid Y coordinate: '{}'", parts[1].trim()))?;
    Ok((x, y))
}

// ---------------------------------------------------------------------------
// W3C Actions payload builders
// ---------------------------------------------------------------------------

/// Build a W3C Actions payload for a pointer click at (x, y).
pub(crate) fn build_click_actions_payload(x: f64, y: f64, button: u32) -> serde_json::Value {
    serde_json::json!({
        "actions": [{
            "type": "pointer",
            "id": "mouse",
            "parameters": {"pointerType": "mouse"},
            "actions": [
                {"type": "pointerMove", "x": x as i64, "y": y as i64, "duration": 0},
                {"type": "pointerDown", "button": button},
                {"type": "pointerUp", "button": button},
            ]
        }]
    })
}

/// Build a W3C Actions payload for a double-click at (x, y).
pub(crate) fn build_double_click_actions_payload(x: f64, y: f64, button: u32) -> serde_json::Value {
    serde_json::json!({
        "actions": [{
            "type": "pointer",
            "id": "mouse",
            "parameters": {"pointerType": "mouse"},
            "actions": [
                {"type": "pointerMove", "x": x as i64, "y": y as i64, "duration": 0},
                {"type": "pointerDown", "button": button},
                {"type": "pointerUp", "button": button},
                {"type": "pointerDown", "button": button},
                {"type": "pointerUp", "button": button},
            ]
        }]
    })
}

/// Build a W3C Actions payload for a scroll at (x, y) with the given deltas.
pub(crate) fn build_scroll_actions_payload(
    x: f64,
    y: f64,
    delta_x: i64,
    delta_y: i64,
) -> serde_json::Value {
    serde_json::json!({
        "actions": [{
            "type": "wheel",
            "id": "wheel",
            "actions": [
                {
                    "type": "scroll",
                    "x": x as i64,
                    "y": y as i64,
                    "deltaX": delta_x,
                    "deltaY": delta_y,
                    "duration": 0,
                }
            ]
        }]
    })
}

/// Build a W3C Actions payload for a drag from `(x1,y1)` to `(x2,y2)`.
pub(crate) fn build_drag_actions_payload(from: (f64, f64), to: (f64, f64)) -> serde_json::Value {
    serde_json::json!({
        "actions": [{
            "type": "pointer",
            "id": "mouse",
            "parameters": {"pointerType": "mouse"},
            "actions": [
                {"type": "pointerMove", "x": from.0 as i64, "y": from.1 as i64, "duration": 0},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerMove", "x": to.0 as i64, "y": to.1 as i64, "duration": 250},
                {"type": "pointerUp", "button": 0},
            ]
        }]
    })
}

/// Build modifier key actions (key down events for held modifiers).
fn build_modifier_key_actions(modifiers: &str) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    use super::actions::parse_key_name;

    let mut down_actions = Vec::new();
    let mut up_actions = Vec::new();

    for part in modifiers.split('+') {
        let part = part.trim();
        if let Some(key_char) = parse_key_name(part) {
            let s = key_char.to_string();
            down_actions.push(serde_json::json!({"type": "keyDown", "value": s}));
            up_actions.push(serde_json::json!({"type": "keyUp", "value": s}));
        }
    }

    // Release in reverse order
    up_actions.reverse();
    (down_actions, up_actions)
}

/// Build a click payload with modifier keys held.
pub(crate) fn build_click_with_modifiers_payload(
    x: f64,
    y: f64,
    button: u32,
    modifiers: &str,
) -> serde_json::Value {
    let (mod_down, mod_up) = build_modifier_key_actions(modifiers);

    // We need two input sources: a key source for modifiers and a pointer source for the click.
    // The actions are synchronized tick-by-tick across sources.
    let max_len = mod_down.len() + mod_up.len() + 3; // move + down + up + modifier downs/ups

    // Build keyboard actions: mod_down..., then pauses for pointer actions, then mod_up...
    let mut key_actions: Vec<serde_json::Value> = Vec::with_capacity(max_len);
    for a in &mod_down {
        key_actions.push(a.clone());
    }
    // Pause during pointer move, down, up
    for _ in 0..3 {
        key_actions.push(serde_json::json!({"type": "pause", "duration": 0}));
    }
    for a in &mod_up {
        key_actions.push(a.clone());
    }

    // Build pointer actions: pauses during mod_down, then move+down+up, pauses during mod_up
    let mut pointer_actions: Vec<serde_json::Value> = Vec::with_capacity(max_len);
    for _ in 0..mod_down.len() {
        pointer_actions.push(serde_json::json!({"type": "pause", "duration": 0}));
    }
    pointer_actions.push(
        serde_json::json!({"type": "pointerMove", "x": x as i64, "y": y as i64, "duration": 0}),
    );
    pointer_actions.push(serde_json::json!({"type": "pointerDown", "button": button}));
    pointer_actions.push(serde_json::json!({"type": "pointerUp", "button": button}));
    for _ in 0..mod_up.len() {
        pointer_actions.push(serde_json::json!({"type": "pause", "duration": 0}));
    }

    serde_json::json!({
        "actions": [
            {
                "type": "key",
                "id": "keyboard",
                "actions": key_actions,
            },
            {
                "type": "pointer",
                "id": "mouse",
                "parameters": {"pointerType": "mouse"},
                "actions": pointer_actions,
            }
        ]
    })
}

/// Emit a success result for a local-session pointer action. Platform-neutral:
/// the daemon-routed path (`daemon_input`) reports through it on every platform.
pub(crate) fn report_local_pointer_ok(command: &str, json: bool, summary: &str) -> Result<()> {
    use ah_domain_types::desktop_protocol::DesktopResult;

    if json {
        let result = DesktopResult {
            session_id: "local".to_string(),
            command: command.to_string(),
            success: true,
            data: Some(serde_json::json!({ "summary": summary })),
            error: None,
        };
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("{summary}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl ClickArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_click(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon performs the click under Agent Harbor's
        // grant; this process only asks.
        if super::daemon_input::routed() {
            let button = match self.button {
                MouseButton::Right => "right",
                MouseButton::Left => "left",
                MouseButton::Middle | MouseButton::Double => anyhow::bail!(
                    "the local macOS pointer provider supports left and right clicks; \
                     `{:?}` is not implemented",
                    self.button
                ),
            };
            let message = super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Click {
                x: self.x,
                y: self.y,
                button: button.to_string(),
                app: self.app.clone(),
            })
            .await?;
            return report_local_pointer_ok("desktop_click", self.json, &message);
        }
        #[cfg(target_os = "macos")]
        {
            let button = match self.button {
                MouseButton::Right => "right",
                // Middle-click and synthetic double-click have no CGEvent
                // equivalent in this provider yet; refuse rather than
                // silently sending a plain left click.
                MouseButton::Middle | MouseButton::Double => {
                    anyhow::bail!(
                        "the local macOS pointer provider supports left and right clicks; \
                         `{:?}` is not implemented",
                        self.button
                    )
                }
                MouseButton::Left => "left",
            };
            super::provider::click_at(self.x, self.y, button).await?;
            report_local_pointer_ok(
                "desktop_click",
                self.json,
                &format!("clicked {button} at ({}, {})", self.x, self.y),
            )
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!(
                "desktop automation is implemented for Linux and macOS; \
                 this platform has no accessibility provider"
            )
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use super::tree::appium_client::AppiumClient;
        use ah_domain_types::desktop_protocol::DesktopResult;

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;
        match super::linux_pointer::ManagedPointerTarget::discover(&target.entity) {
            Ok(Some(managed)) => {
                let (button, count) = match self.button {
                    MouseButton::Left => ("left", 1),
                    MouseButton::Right => ("right", 1),
                    MouseButton::Middle => ("middle", 1),
                    MouseButton::Double => ("left", 2),
                };
                let result =
                    managed.click(self.x, self.y, button, count, self.modifiers.as_deref());
                return finish_managed_pointer_result(
                    ManagedPointerReport::new(
                        self.json,
                        &target.entity.id,
                        "desktop_click",
                        "pointer.click",
                        "CLICK_FAILED",
                    ),
                    result,
                    serde_json::json!({
                        "x": self.x,
                        "y": self.y,
                        "button": format!("{:?}", self.button).to_lowercase(),
                        "provider": "wlrctl",
                    }),
                    &format!(
                        "Clicked at ({}, {}) with {:?} button.",
                        self.x, self.y, self.button
                    ),
                );
            }
            Ok(None) => {}
            Err(error) => {
                return finish_managed_pointer_result(
                    ManagedPointerReport::new(
                        self.json,
                        &target.entity.id,
                        "desktop_click",
                        "pointer.click",
                        "CLICK_FAILED",
                    ),
                    Err(error),
                    serde_json::Value::Null,
                    "",
                );
            }
        }
        let button_id = self.button.button_id();
        let payload = if let Some(ref mods) = self.modifiers {
            build_click_with_modifiers_payload(self.x, self.y, button_id, mods)
        } else if matches!(self.button, MouseButton::Double) {
            build_double_click_actions_payload(self.x, self.y, button_id)
        } else {
            build_click_actions_payload(self.x, self.y, button_id)
        };

        // Appium's Linux driver can expose accessibility while rejecting pointer
        // actions outside nested KWin. Treat the complete Appium exchange as one
        // attempt: transport and session-setup failures are just as eligible for
        // the managed-sway input path as a WebDriver action rejection.
        let client = AppiumClient::new(target.endpoint());
        let mut webdriver_session_id = None;
        let appium_result = match tokio::time::timeout(INTERACTIVE_APPIUM_REQUEST_TIMEOUT, async {
            client.check_status().await?;
            let session_id = client.create_session(self.app.as_deref()).await?;
            webdriver_session_id = Some(session_id.clone());
            client.perform_actions(&session_id, &payload).await
        })
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow::anyhow!(
                "Appium click attempt timed out after {:?}",
                INTERACTIVE_APPIUM_REQUEST_TIMEOUT
            )),
        };

        // Cleanup must neither extend the interactive attempt indefinitely nor
        // turn a successful Appium click into a sway click that repeats input.
        if let Some(session_id) = webdriver_session_id {
            let _ = tokio::time::timeout(
                APPIUM_SESSION_CLEANUP_TIMEOUT,
                client.delete_session(&session_id),
            )
            .await;
        }

        let result = appium_result;

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_click".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "x": self.x,
                            "y": self.y,
                            "button": format!("{:?}", self.button).to_lowercase(),
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!(
                        "Clicked at ({}, {}) with {:?} button.",
                        self.x, self.y, self.button
                    );
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_click".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "pointer.click".into(),
                            code: "CLICK_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Verify coordinates are within the screen bounds".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct ManagedPointerReport<'a> {
    json: bool,
    session_id: &'a str,
    command: &'a str,
    capability: &'a str,
    code: &'a str,
}

#[cfg(target_os = "linux")]
impl<'a> ManagedPointerReport<'a> {
    fn new(
        json: bool,
        session_id: &'a str,
        command: &'a str,
        capability: &'a str,
        code: &'a str,
    ) -> Self {
        Self {
            json,
            session_id,
            command,
            capability,
            code,
        }
    }
}

#[cfg(target_os = "linux")]
fn finish_managed_pointer_result(
    report: ManagedPointerReport<'_>,
    result: Result<()>,
    data: serde_json::Value,
    summary: &str,
) -> Result<()> {
    match result {
        Ok(()) => {
            if report.json {
                let dr = ah_domain_types::desktop_protocol::DesktopResult {
                    session_id: report.session_id.to_string(),
                    command: report.command.to_string(),
                    success: true,
                    data: Some(data),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                println!("{summary}");
            }
            Ok(())
        }
        Err(error) => {
            if report.json {
                let dr = ah_domain_types::desktop_protocol::DesktopResult {
                    session_id: report.session_id.to_string(),
                    command: report.command.to_string(),
                    success: false,
                    data: None,
                    error: Some(ah_domain_types::desktop_protocol::DesktopError {
                        session_id: report.session_id.to_string(),
                        source: "wlrctl".into(),
                        capability: report.capability.into(),
                        code: report.code.into(),
                        message: error.to_string(),
                        recovery_hint: "Verify the managed Wayland display is alive and the coordinates are within its active output".into(),
                    }),
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            }
            Err(error)
        }
    }
}

impl ScrollArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_scroll(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon scrolls. The vertical-only restriction
        // is the same one the local macOS provider always had.
        if super::daemon_input::routed() {
            let delta = match self.direction {
                ScrollDirection::Up => self.amount,
                ScrollDirection::Down => -self.amount,
                ScrollDirection::Left | ScrollDirection::Right => anyhow::bail!(
                    "the local macOS pointer provider implements vertical scrolling only"
                ),
            };
            let message = super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Scroll {
                x: self.x,
                y: self.y,
                delta_y: delta as i32,
                app: self.app.clone(),
            })
            .await?;
            return report_local_pointer_ok("desktop_scroll", self.json, &message);
        }
        #[cfg(target_os = "macos")]
        {
            // CGEvent scroll deltas are positive-up; the CLI's Down/Right
            // directions are positive-down, so invert.
            let delta = match self.direction {
                ScrollDirection::Up => self.amount,
                ScrollDirection::Down => -self.amount,
                ScrollDirection::Left | ScrollDirection::Right => anyhow::bail!(
                    "the local macOS pointer provider implements vertical scrolling only"
                ),
            };
            super::provider::scroll_at(self.x, self.y, delta as i32).await?;
            report_local_pointer_ok(
                "desktop_scroll",
                self.json,
                &format!(
                    "scrolled {:?} by {} at ({}, {})",
                    self.direction, self.amount, self.x, self.y
                ),
            )
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!(
                "desktop automation is implemented for Linux and macOS; \
                 this platform has no accessibility provider"
            )
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use super::tree::appium_client::AppiumClient;
        use ah_domain_types::desktop_protocol::DesktopResult;

        let reversed_amount = self.amount.checked_neg().ok_or_else(|| {
            anyhow::anyhow!(
                "scroll amount {} cannot be safely reversed for {:?} scrolling",
                self.amount,
                self.direction
            )
        })?;
        let (delta_x, delta_y) = match self.direction {
            ScrollDirection::Up => (0, reversed_amount),
            ScrollDirection::Down => (0, self.amount),
            ScrollDirection::Left => (reversed_amount, 0),
            ScrollDirection::Right => (self.amount, 0),
        };

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;
        match super::linux_pointer::ManagedPointerTarget::discover(&target.entity) {
            Ok(Some(managed)) => {
                let result = managed.scroll(self.x, self.y, delta_x, delta_y);
                return finish_managed_pointer_result(
                    ManagedPointerReport::new(
                        self.json,
                        &target.entity.id,
                        "desktop_scroll",
                        "pointer.scroll",
                        "SCROLL_FAILED",
                    ),
                    result,
                    serde_json::json!({
                        "x": self.x,
                        "y": self.y,
                        "direction": format!("{:?}", self.direction).to_lowercase(),
                        "amount": self.amount,
                        "provider": "wlrctl",
                    }),
                    &format!(
                        "Scrolled {:?} by {} at ({}, {}).",
                        self.direction, self.amount, self.x, self.y
                    ),
                );
            }
            Ok(None) => {}
            Err(error) => {
                return finish_managed_pointer_result(
                    ManagedPointerReport::new(
                        self.json,
                        &target.entity.id,
                        "desktop_scroll",
                        "pointer.scroll",
                        "SCROLL_FAILED",
                    ),
                    Err(error),
                    serde_json::Value::Null,
                    "",
                );
            }
        }
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let payload = build_scroll_actions_payload(self.x, self.y, delta_x, delta_y);
        let result = client.perform_actions(&webdriver_session_id, &payload).await;

        let _ = client.delete_session(&webdriver_session_id).await;

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_scroll".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "x": self.x,
                            "y": self.y,
                            "direction": format!("{:?}", self.direction).to_lowercase(),
                            "amount": self.amount,
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!(
                        "Scrolled {:?} by {} at ({}, {}).",
                        self.direction, self.amount, self.x, self.y
                    );
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_scroll".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "pointer.scroll".into(),
                            code: "SCROLL_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Verify coordinates are within the screen bounds".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }
}

impl DragArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_drag(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon drags under Agent Harbor's grant.
        if super::daemon_input::routed() {
            let from = parse_coordinate_pair(&self.from)?;
            let to = parse_coordinate_pair(&self.to)?;
            let message = super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Drag {
                from,
                to,
                app: self.app.clone(),
            })
            .await?;
            return report_local_pointer_ok("desktop_drag", self.json, &message);
        }
        #[cfg(target_os = "macos")]
        {
            let from = parse_coordinate_pair(&self.from)?;
            let to = parse_coordinate_pair(&self.to)?;
            super::provider::drag(from, to).await?;
            report_local_pointer_ok(
                "desktop_drag",
                self.json,
                &format!("dragged {:?} -> {:?}", from, to),
            )
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = &self;
            anyhow::bail!(
                "desktop automation is implemented for Linux and macOS; \
                 this platform has no accessibility provider"
            )
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use super::tree::appium_client::AppiumClient;
        use ah_domain_types::desktop_protocol::DesktopResult;

        let from = parse_coordinate_pair(&self.from)?;
        let to = parse_coordinate_pair(&self.to)?;

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;
        match super::linux_pointer::ManagedPointerTarget::discover(&target.entity) {
            Ok(Some(managed)) => {
                let result = managed.drag(from, to);
                return finish_managed_pointer_result(
                    ManagedPointerReport::new(
                        self.json,
                        &target.entity.id,
                        "desktop_drag",
                        "pointer.drag",
                        "DRAG_FAILED",
                    ),
                    result,
                    serde_json::json!({
                        "from": {"x": from.0, "y": from.1},
                        "to": {"x": to.0, "y": to.1},
                        "provider": "wlrctl",
                    }),
                    &format!(
                        "Dragged from ({}, {}) to ({}, {}).",
                        from.0, from.1, to.0, to.1
                    ),
                );
            }
            Ok(None) => {}
            Err(error) => {
                return finish_managed_pointer_result(
                    ManagedPointerReport::new(
                        self.json,
                        &target.entity.id,
                        "desktop_drag",
                        "pointer.drag",
                        "DRAG_FAILED",
                    ),
                    Err(error),
                    serde_json::Value::Null,
                    "",
                );
            }
        }
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let payload = build_drag_actions_payload(from, to);
        let result = client.perform_actions(&webdriver_session_id, &payload).await;

        let _ = client.delete_session(&webdriver_session_id).await;

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_drag".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "from": {"x": from.0, "y": from.1},
                            "to": {"x": to.0, "y": to.1},
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!(
                        "Dragged from ({}, {}) to ({}, {}).",
                        from.0, from.1, to.0, to.1
                    );
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_drag".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "pointer.drag".into(),
                            code: "DRAG_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Verify coordinates are within the screen bounds".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ---- coordinate parsing ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_coordinate_pair_valid() {
        let (x, y) = parse_coordinate_pair("100,200").unwrap();
        assert!((x - 100.0).abs() < f64::EPSILON);
        assert!((y - 200.0).abs() < f64::EPSILON);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_coordinate_pair_with_spaces() {
        let (x, y) = parse_coordinate_pair(" 50.5 , 75.3 ").unwrap();
        assert!((x - 50.5).abs() < f64::EPSILON);
        assert!((y - 75.3).abs() < f64::EPSILON);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_coordinate_pair_negative() {
        let (x, y) = parse_coordinate_pair("-10,20").unwrap();
        assert!((x - (-10.0)).abs() < f64::EPSILON);
        assert!((y - 20.0).abs() < f64::EPSILON);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_coordinate_pair_invalid_format() {
        assert!(parse_coordinate_pair("100").is_err());
        assert!(parse_coordinate_pair("100,200,300").is_err());
        assert!(parse_coordinate_pair("abc,def").is_err());
        assert!(parse_coordinate_pair("").is_err());
    }

    // ---- click payload ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_click_payload_structure() {
        let payload = build_click_actions_payload(100.0, 200.0, 0);
        let actions = payload["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 1);

        let pointer = &actions[0];
        assert_eq!(pointer["type"], "pointer");
        assert_eq!(pointer["id"], "mouse");
        assert_eq!(pointer["parameters"]["pointerType"], "mouse");

        let ptr_actions = pointer["actions"].as_array().unwrap();
        assert_eq!(ptr_actions.len(), 3);

        // pointerMove
        assert_eq!(ptr_actions[0]["type"], "pointerMove");
        assert_eq!(ptr_actions[0]["x"], 100);
        assert_eq!(ptr_actions[0]["y"], 200);

        // pointerDown
        assert_eq!(ptr_actions[1]["type"], "pointerDown");
        assert_eq!(ptr_actions[1]["button"], 0);

        // pointerUp
        assert_eq!(ptr_actions[2]["type"], "pointerUp");
        assert_eq!(ptr_actions[2]["button"], 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_click_right_button() {
        let payload = build_click_actions_payload(50.0, 60.0, 2);
        let ptr_actions = payload["actions"][0]["actions"].as_array().unwrap();
        assert_eq!(ptr_actions[1]["button"], 2);
        assert_eq!(ptr_actions[2]["button"], 2);
    }

    // ---- double-click payload ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_double_click_payload() {
        let payload = build_double_click_actions_payload(100.0, 200.0, 0);
        let ptr_actions = payload["actions"][0]["actions"].as_array().unwrap();
        // move + down + up + down + up = 5
        assert_eq!(ptr_actions.len(), 5);
        assert_eq!(ptr_actions[0]["type"], "pointerMove");
        assert_eq!(ptr_actions[1]["type"], "pointerDown");
        assert_eq!(ptr_actions[2]["type"], "pointerUp");
        assert_eq!(ptr_actions[3]["type"], "pointerDown");
        assert_eq!(ptr_actions[4]["type"], "pointerUp");
    }

    // ---- scroll payload ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_scroll_payload_down() {
        let payload = build_scroll_actions_payload(50.0, 100.0, 0, 120);
        let actions = payload["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 1);

        let wheel = &actions[0];
        assert_eq!(wheel["type"], "wheel");
        assert_eq!(wheel["id"], "wheel");

        let scroll_actions = wheel["actions"].as_array().unwrap();
        assert_eq!(scroll_actions.len(), 1);
        assert_eq!(scroll_actions[0]["type"], "scroll");
        assert_eq!(scroll_actions[0]["x"], 50);
        assert_eq!(scroll_actions[0]["y"], 100);
        assert_eq!(scroll_actions[0]["deltaX"], 0);
        assert_eq!(scroll_actions[0]["deltaY"], 120);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_scroll_payload_left() {
        let payload = build_scroll_actions_payload(0.0, 0.0, -200, 0);
        let scroll_actions = payload["actions"][0]["actions"].as_array().unwrap();
        assert_eq!(scroll_actions[0]["deltaX"], -200);
        assert_eq!(scroll_actions[0]["deltaY"], 0);
    }

    // ---- drag payload ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_drag_payload_structure() {
        let payload = build_drag_actions_payload((10.0, 20.0), (300.0, 400.0));
        let actions = payload["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 1);

        let pointer = &actions[0];
        assert_eq!(pointer["type"], "pointer");

        let ptr_actions = pointer["actions"].as_array().unwrap();
        assert_eq!(ptr_actions.len(), 4);

        // Move to start
        assert_eq!(ptr_actions[0]["type"], "pointerMove");
        assert_eq!(ptr_actions[0]["x"], 10);
        assert_eq!(ptr_actions[0]["y"], 20);

        // Press
        assert_eq!(ptr_actions[1]["type"], "pointerDown");
        assert_eq!(ptr_actions[1]["button"], 0);

        // Move to end (with duration for smooth drag)
        assert_eq!(ptr_actions[2]["type"], "pointerMove");
        assert_eq!(ptr_actions[2]["x"], 300);
        assert_eq!(ptr_actions[2]["y"], 400);
        assert_eq!(ptr_actions[2]["duration"], 250);

        // Release
        assert_eq!(ptr_actions[3]["type"], "pointerUp");
        assert_eq!(ptr_actions[3]["button"], 0);
    }

    // ---- click with modifiers ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_click_with_modifiers_payload() {
        let payload = build_click_with_modifiers_payload(100.0, 200.0, 0, "ctrl");
        let actions = payload["actions"].as_array().unwrap();
        // Should have keyboard and pointer sources
        assert_eq!(actions.len(), 2);

        let keyboard = &actions[0];
        assert_eq!(keyboard["type"], "key");
        let key_actions = keyboard["actions"].as_array().unwrap();
        // keyDown(ctrl), pause, pause, pause, keyUp(ctrl) = 5
        assert_eq!(key_actions.len(), 5);
        assert_eq!(key_actions[0]["type"], "keyDown");
        assert_eq!(key_actions[4]["type"], "keyUp");

        let pointer = &actions[1];
        assert_eq!(pointer["type"], "pointer");
        let ptr_actions = pointer["actions"].as_array().unwrap();
        // pause, pointerMove, pointerDown, pointerUp, pause = 5
        assert_eq!(ptr_actions.len(), 5);
        assert_eq!(ptr_actions[0]["type"], "pause");
        assert_eq!(ptr_actions[1]["type"], "pointerMove");
        assert_eq!(ptr_actions[2]["type"], "pointerDown");
        assert_eq!(ptr_actions[3]["type"], "pointerUp");
        assert_eq!(ptr_actions[4]["type"], "pause");
    }

    // ---- MouseButton ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_mouse_button_ids() {
        assert_eq!(MouseButton::Left.button_id(), 0);
        assert_eq!(MouseButton::Middle.button_id(), 1);
        assert_eq!(MouseButton::Right.button_id(), 2);
        assert_eq!(MouseButton::Double.button_id(), 0);
    }
}
