// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-1 launcher control logic and Slint shell.
//!
//! M12a intentionally stops at the empty launcher window, hotkey plumbing, and
//! dismissal behavior. Later M12 milestones add the form, tray, and Tier-2 RPC
//! integration.

use std::{env, ffi::OsString, sync::Arc};

use anyhow::{Context, anyhow};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use slint::{CloseRequestResponse, ComponentHandle};

slint::slint! {
    export component LauncherWindow inherits Window {
        callback request-hide();
        callback drive-focus-loss-for-test();

        title: "Agent Harbor";
        width: 800px;
        height: 600px;
        background: #111318;
        always-on-top: true;
        forward-focus: key-handler;

        key-handler := FocusScope {
            width: parent.width;
            height: parent.height;

            key-pressed(event) => {
                if (event.text == Key.Escape) {
                    root.request-hide();
                    accept
                } else {
                    reject
                }
            }

            focus-lost(reason) => {
                root.request-hide();
            }
        }

        drive-focus-loss-for-test => {
            key-handler.focus();
            key-handler.clear-focus();
        }
    }
}

/// Default window width required by M12a.
pub const DEFAULT_WINDOW_WIDTH: u32 = 800;

/// Default window height required by M12a.
pub const DEFAULT_WINDOW_HEIGHT: u32 = 600;

/// Environment variable used to configure the launcher global hotkey.
pub const HOTKEY_ENV_VAR: &str = "AH_TIER1_HOTKEY";

/// Runtime configuration for the Tier-1 launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier1Config {
    /// Global hotkey in `global-hotkey` string syntax, for example
    /// `Super+Shift+Space` or `Cmd+Shift+Space`.
    pub hotkey: String,
}

impl Default for Tier1Config {
    fn default() -> Self {
        Self {
            hotkey: default_hotkey_string().to_owned(),
        }
    }
}

impl Tier1Config {
    /// Build launcher configuration from command-line arguments and the
    /// `AH_TIER1_HOTKEY` environment variable.
    pub fn from_args_and_env<I, S>(args: I) -> anyhow::Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut config = Self {
            hotkey: env::var(HOTKEY_ENV_VAR)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| default_hotkey_string().to_owned()),
        };

        let mut args = args.into_iter().map(Into::into);
        let _program = args.next();
        while let Some(arg) = args.next() {
            let arg = arg.into_string().map_err(|_| anyhow!("arguments must be valid UTF-8"))?;
            if let Some(value) = arg.strip_prefix("--hotkey=") {
                config.hotkey = validate_hotkey_value(value)?;
            } else if arg == "--hotkey" {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow!("--hotkey requires a value"))?
                    .into_string()
                    .map_err(|_| anyhow!("--hotkey value must be valid UTF-8"))?;
                config.hotkey = validate_hotkey_value(&value)?;
            } else {
                return Err(anyhow!("unsupported argument: {arg}"));
            }
        }

        // Validate the environment-provided default too.
        config.hotkey = validate_hotkey_value(&config.hotkey)?;
        Ok(config)
    }

    fn hotkey(&self) -> anyhow::Result<HotKey> {
        self.hotkey
            .parse::<HotKey>()
            .with_context(|| format!("invalid hotkey '{}'", self.hotkey))
    }
}

/// Main-thread controller for the Slint launcher window.
pub struct LauncherController {
    ui: LauncherWindow,
}

impl LauncherController {
    /// Create the hidden 800x600 launcher window and install local dismissal
    /// handlers. The window is not shown until [`Self::show`] or
    /// [`Self::toggle`] is called.
    pub fn new() -> anyhow::Result<Self> {
        let ui = LauncherWindow::new().context("failed to create Slint launcher window")?;
        let window = ui.window();
        window.set_size(slint::PhysicalSize::new(
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
        ));

        let weak_for_hide = ui.as_weak();
        ui.on_request_hide(move || {
            if let Some(ui) = weak_for_hide.upgrade() {
                let _ = ui.hide();
            }
        });

        let weak_for_close = ui.as_weak();
        window.on_close_requested(move || {
            if let Some(ui) = weak_for_close.upgrade() {
                let _ = ui.hide();
            }
            CloseRequestResponse::KeepWindowShown
        });

        Ok(Self { ui })
    }

    /// Return true when the underlying Slint window is visible.
    pub fn is_visible(&self) -> bool {
        self.ui.window().is_visible()
    }

    /// Expose the underlying Slint window for smoke tests and future host
    /// integrations that need platform-window metadata.
    pub fn window(&self) -> &slint::Window {
        self.ui.window()
    }

    /// Show the launcher window.
    pub fn show(&self) -> anyhow::Result<()> {
        self.ui.show().context("failed to show launcher window")
    }

    /// Hide the launcher window.
    pub fn hide(&self) -> anyhow::Result<()> {
        self.ui.hide().context("failed to hide launcher window")
    }

    /// Toggle visibility. This is the action bound to the global hotkey.
    pub fn toggle(&self) -> anyhow::Result<()> {
        if self.is_visible() {
            self.hide()
        } else {
            self.show()
        }
    }

    /// Synthetic hotkey entry point used by tests and by the global hotkey
    /// event bridge.
    pub fn handle_hotkey_activated(&self) -> anyhow::Result<()> {
        self.toggle()
    }

    /// Exercise Slint's actual `FocusScope.focus-lost` path under the testing
    /// backend, which does not provide a desktop compositor to take focus away.
    /// If the Slint `focus-lost` callback stops requesting hide, this hook will
    /// stop hiding the window too.
    #[doc(hidden)]
    pub fn drive_focus_loss_for_test(&self) {
        self.ui.invoke_drive_focus_loss_for_test();
    }

    fn weak(&self) -> slint::Weak<LauncherWindow> {
        self.ui.as_weak()
    }
}

/// Run the Tier-1 launcher until the Slint event loop exits.
pub fn run(config: Tier1Config) -> anyhow::Result<()> {
    let controller = LauncherController::new()?;
    let _hotkey = RegisteredHotKey::new(config.hotkey()?, controller.weak())?;
    slint::run_event_loop().context("Slint event loop failed")
}

struct RegisteredHotKey {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
}

impl RegisteredHotKey {
    fn new(hotkey: HotKey, launcher: slint::Weak<LauncherWindow>) -> anyhow::Result<Self> {
        let manager =
            GlobalHotKeyManager::new().context("failed to create global hotkey manager")?;
        manager
            .register(hotkey)
            .with_context(|| format!("failed to register global hotkey {hotkey}"))?;

        let hotkey_id = hotkey.id();
        let launcher = Arc::new(launcher);
        GlobalHotKeyEvent::set_event_handler(Some({
            let launcher = Arc::clone(&launcher);
            move |event: GlobalHotKeyEvent| {
                if event.id() != hotkey_id || event.state() != HotKeyState::Pressed {
                    return;
                }

                let launcher = Arc::clone(&launcher);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = launcher.upgrade() {
                        let _ = if ui.window().is_visible() {
                            ui.hide()
                        } else {
                            ui.show()
                        };
                    }
                });
            }
        }));

        Ok(Self { manager, hotkey })
    }
}

impl Drop for RegisteredHotKey {
    fn drop(&mut self) {
        let _ = self.manager.unregister(self.hotkey);
    }
}

fn default_hotkey_string() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Shift+Space"
    }

    #[cfg(not(target_os = "macos"))]
    {
        "Super+Shift+Space"
    }
}

fn validate_hotkey_value(value: &str) -> anyhow::Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("hotkey must not be empty"));
    }
    trimmed
        .parse::<HotKey>()
        .with_context(|| format!("invalid hotkey '{trimmed}'"))?;
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cli_hotkey_override() {
        let config = Tier1Config::from_args_and_env(["ah-tier1", "--hotkey", "Ctrl+Shift+Space"])
            .expect("valid hotkey");

        assert_eq!(config.hotkey, "Ctrl+Shift+Space");
    }
}
