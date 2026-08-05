// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform dispatch for desktop automation primitives.
//!
//! Every `ah desktop` verb needs the same handful of operations — read the
//! accessibility tree, act on an element, synthesize input — but the machinery
//! behind them is per-platform:
//!
//! | Platform | Tree source | Input source |
//! |----------|-------------|--------------|
//! | Linux    | AT-SPI via the Appium WebDriver session | Appium actions |
//! | macOS    | `AXUIElement` against the local login session | `CGEvent` |
//!
//! Routing through one module keeps the per-verb command code platform-free,
//! so a change to the vocabulary or the session-resolution rules lands in a
//! single place instead of fifteen `#[cfg]` blocks.
//!
//! Mock sessions short-circuit ahead of both, so tests exercise the command
//! surface without a desktop of any kind.

use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::Result;

/// Resolve the accessibility tree for `app` (or the whole desktop).
///
/// `session`, `force_new` and `endpoint` are the Linux session-plumbing
/// parameters; macOS drives the local login session and ignores them beyond
/// honouring an explicit mock session.
pub async fn fetch_tree(
    session: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
    max_depth: u32,
) -> Result<AccessibilityNode> {
    // A mock session must win on every platform: it is how the command surface
    // is tested where no desktop exists at all.
    if let Some(tree) = super::session::mock_tree_if_mock_session(session, endpoint).await? {
        return Ok(tree);
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (force_new, endpoint);
        let app = app.map(str::to_string);
        // The AX API is synchronous and blocking; keep it off the async runtime.
        return tokio::task::spawn_blocking(move || {
            super::macos_substrate::desktop_tree(app.as_deref(), max_depth)
        })
        .await?;
    }

    #[cfg(target_os = "linux")]
    {
        let _ = max_depth;
        return super::elements::fetch_tree_for_provider(session, force_new, endpoint, app).await;
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (session, force_new, endpoint, app, max_depth);
        anyhow::bail!(
            "desktop automation is implemented for Linux and macOS; \
             this platform has no accessibility provider"
        )
    }
}

/// Type text at the current keyboard focus.
pub async fn type_text(text: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let text = text.to_string();
        return tokio::task::spawn_blocking(move || super::macos_substrate::type_text(&text))
            .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        anyhow::bail!("typing is routed through the Appium session on this platform")
    }
}

/// Press a key combination such as `cmd+shift+p` or `Return`.
pub async fn press_key(combo: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let combo = combo.to_string();
        return tokio::task::spawn_blocking(move || super::macos_substrate::press_key(&combo))
            .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = combo;
        anyhow::bail!("key events are routed through the Appium session on this platform")
    }
}

/// Perform an accessibility action on the element at `path`.
pub async fn perform_action(path: &str, action: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let (path, action) = (path.to_string(), action.to_string());
        return tokio::task::spawn_blocking(move || {
            let element = super::macos_substrate::element_at_path(&path)?;
            element.perform_action(&action)
        })
        .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, action);
        anyhow::bail!("element actions are routed through the Appium session on this platform")
    }
}

/// Give keyboard focus to the element at `path`.
pub async fn focus_element(path: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let path = path.to_string();
        return tokio::task::spawn_blocking(move || {
            let element = super::macos_substrate::element_at_path(&path)?;
            element.set_focused()
        })
        .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        anyhow::bail!("focus is routed through the Appium session on this platform")
    }
}

/// Click at absolute screen coordinates.
pub async fn click_at(x: f64, y: f64, button: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let button = button.to_string();
        return tokio::task::spawn_blocking(move || {
            super::macos_substrate::click_at(x, y, &button)
        })
        .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (x, y, button);
        anyhow::bail!("pointer events are routed through the Appium session on this platform")
    }
}

/// Scroll at absolute screen coordinates by a number of lines.
pub async fn scroll_at(x: f64, y: f64, delta_y: i32) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        return tokio::task::spawn_blocking(move || {
            super::macos_substrate::scroll_at(x, y, delta_y)
        })
        .await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (x, y, delta_y);
        anyhow::bail!("scroll events are routed through the Appium session on this platform")
    }
}

/// Drag from one screen coordinate to another.
pub async fn drag(from: (f64, f64), to: (f64, f64)) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        return tokio::task::spawn_blocking(move || super::macos_substrate::drag(from, to)).await?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (from, to);
        anyhow::bail!("drag events are routed through the Appium session on this platform")
    }
}

/// Whether this platform drives the user's real, already-running desktop.
///
/// Callers surface this so an operator understands that automation is about to
/// move their cursor and type into their session, rather than into an isolated
/// nested one.
pub fn drives_local_session() -> bool {
    cfg!(target_os = "macos")
}
