// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-url-handler register | unregister | status`: the user's handler of
//! `agent-harbor://`, per user and without elevation
//! (`specs/Handling-AH-URL-Scheme.md` AUL-AREQ6, operator 2026-12-04).
//!
//! Each system's module holds the pure parts (what is written, how a handler
//! is recognised), compiled and tested on every system, and the part that
//! applies them, compiled on that system only and tested there.

pub mod linux;
pub mod macos;
pub mod windows;

use std::path::Path;

/// Who handles the scheme now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handler {
    /// Nothing is registered.
    None,
    /// This handler, as `register` made it.
    ThisHandler,
    /// The desktop app, which handles links itself when installed
    /// (§ OS Integrations): `register` does not replace it without `--force`.
    App(String),
    /// Another application, named as the system names it.
    Other(String),
}

impl Handler {
    /// The handler as `status` words it.
    pub fn describe(&self) -> String {
        match self {
            Self::None => "no application handles agent-harbor:// links".to_string(),
            Self::ThisHandler => "agent-harbor:// links are handled by ah-url-handler".to_string(),
            Self::App(name) => {
                format!("agent-harbor:// links are handled by the Agent Harbor app ({name})")
            }
            Self::Other(name) => format!("agent-harbor:// links are handled by {name}"),
        }
    }
}

/// The refusal of `register` over the app's registration (AUL-AREQ6).
pub fn refuse_over_app(name: &str) -> String {
    format!(
        "the Agent Harbor app ({name}) handles agent-harbor:// links, and it is the handler \
         when installed; pass --force to make ah-url-handler the handler instead"
    )
}

/// Make the handler at `exe` the user's handler of the scheme, recording
/// `ah` (the `ah` it runs, where the system needs it recorded). Refuses over
/// the app's registration unless `force`. Returns what was done.
pub fn register(exe: &Path, ah: Option<&Path>, force: bool) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        macos::register(exe, ah, force)
    }
    #[cfg(windows)]
    {
        let _ = ah;
        windows::register(exe, force)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = ah;
        linux::register(exe, force)
    }
}

/// Remove what `register` made, and nothing else.
pub fn unregister() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        macos::unregister()
    }
    #[cfg(windows)]
    {
        windows::unregister()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        linux::unregister()
    }
}

/// Who handles the scheme now.
pub fn status() -> Result<Handler, String> {
    #[cfg(target_os = "macos")]
    {
        macos::current_handler()
    }
    #[cfg(windows)]
    {
        windows::current_handler()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        linux::current_handler()
    }
}
