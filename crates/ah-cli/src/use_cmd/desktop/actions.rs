// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {action,focus,type,key}` — semantic accessibility actions
//! via the Appium WebDriver protocol.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use anyhow::{Context, Result};
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Invoke an accessibility action on an element (click, activate, set_value, etc.)
#[derive(Args, Clone, Debug)]
pub struct DoActionArgs {
    /// Element path (e.g., "/app/frame[0]/push button[0]")
    pub path: String,

    /// Action to invoke (click, activate, set_value, select, expand, scroll)
    pub action: String,

    /// Optional value for actions that need one (e.g., set_value)
    #[arg(long)]
    pub value: Option<String>,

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

/// Set keyboard focus to an element
#[derive(Args, Clone, Debug)]
pub struct FocusArgs {
    /// Element path (e.g., "/app/frame[0]/text[0]")
    pub path: String,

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

/// Type text at current focus
#[derive(Args, Clone, Debug)]
pub struct TypeArgs {
    /// Text to type
    pub text: String,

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

    /// Optional human-cadence options as a JSON object (Computer-Use
    /// M8.a, Phase D). Example: `--cadence '{"preset":"texting"}'`. See
    /// `ah-domain-types::desktop_cadence::TypingCadenceOpts` for the
    /// full schema. When omitted, the runtime uses the platform's
    /// untimed `sendKeys` fast-path.
    #[arg(long)]
    pub cadence: Option<String>,
}

/// Press a key combination (e.g., "ctrl+s", "alt+F4", "Return")
#[derive(Args, Clone, Debug)]
pub struct KeyArgs {
    /// Key combination (e.g., "ctrl+s", "alt+F4", "Return", "Tab")
    pub key: String,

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

// ---------------------------------------------------------------------------
// Path-to-XPath conversion
// ---------------------------------------------------------------------------

/// Convert an element path like `/app/frame[0]/push button[0]` to an XPath
/// expression compatible with the Appium AT-SPI driver.
///
/// The AT-SPI driver uses tag names that match the role names from the XML
/// source. Path segments with indices like `push button[0]` become
/// `push button[1]` in XPath (1-based indexing). Segments without indices stay
/// unindexed: parsed tree paths omit ancestor indices, so adding `[1]` would
/// change which element the path names.
pub(crate) fn path_to_xpath(path: &str) -> String {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return "//*".to_string();
    }

    let mut xpath = String::new();
    for segment in split_path_segments(trimmed) {
        let (role, idx) = parse_segment(&segment);
        xpath.push('/');
        xpath.push_str(&xpath_name_test(role));
        if let Some(idx) = idx {
            // parse_segment only returns representable zero-based indices.
            xpath.push_str(&format!("[{}]", idx + 1));
        }
    }
    xpath
}

/// Return an XPath node test for an AT-SPI source element name.
///
/// Tree-generated paths normally contain XML names such as `document_web`.
/// Using `name()` for any other input keeps legacy role-like paths usable
/// without allowing brackets, quotes, or operators to become XPath syntax.
fn xpath_name_test(name: &str) -> String {
    if is_unprefixed_xpath_name(name) {
        name.to_string()
    } else {
        format!("*[name()={}]", xpath_string_literal(name))
    }
}

/// Recognize a conservative subset of XML NCNames that are also safe as an
/// unprefixed XPath node test. In particular, a colon would be interpreted as
/// a namespace prefix by XPath and can fail when the driver has no binding.
fn is_unprefixed_xpath_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Quote an arbitrary string as an XPath 1.0 literal.
fn xpath_string_literal(value: &str) -> String {
    if !value.contains('\'') {
        return format!("'{value}'");
    }
    if !value.contains('"') {
        return format!("\"{value}\"");
    }

    let mut parts = Vec::new();
    for (index, part) in value.split('\'').enumerate() {
        if index > 0 {
            parts.push("\"'\"".to_string());
        }
        if !part.is_empty() {
            parts.push(format!("'{part}'"));
        }
    }
    format!("concat({})", parts.join(","))
}

/// Split a path string into segments, respecting that role names can contain
/// spaces (e.g., "push button"). Segments are separated by `/` but only when
/// the `/` is not inside a role name.
///
/// The heuristic: split on `/`, then look for `[N]` suffixes. If a segment
/// does not end with `]` or a known single-word role, and the next segment
/// starts with a lowercase letter, merge them.
fn split_path_segments(path: &str) -> Vec<String> {
    let raw_parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut segments = Vec::new();
    let mut i = 0;

    while i < raw_parts.len() {
        let mut seg = raw_parts[i].to_string();
        i += 1;

        // Merge subsequent parts that look like continuations of a multi-word
        // role (e.g., "push" + "button[0]") rather than child paths.
        // A continuation does NOT start with a known top-level role prefix and
        // does not contain '/'.
        while i < raw_parts.len() && is_role_continuation(raw_parts[i], &seg) {
            seg.push(' ');
            seg.push_str(raw_parts[i]);
            i += 1;
        }

        segments.push(seg);
    }

    segments
}

/// Check if `next` looks like a continuation of a multi-word role name
/// rather than a new child path segment.
///
/// We treat it as a continuation if the combined `current + " " + next`
/// (without index) is a known multi-word role.
fn is_role_continuation(_next: &str, _current: &str) -> bool {
    // For the AT-SPI driver, multi-word roles in paths are encoded with spaces
    // in the path segments themselves (e.g., the path field already has
    // "push button[0]"). Since our paths come from the tree parser which
    // preserves role names, we don't need to merge slash-separated parts.
    false
}

/// Parse a path segment into (role, optional 0-based index).
///
/// Examples:
///   "push button[0]" -> ("push button", Some(0))
///   "frame"          -> ("frame", None)
///   "text[2]"        -> ("text", Some(2))
///
/// A malformed or unrepresentable suffix is part of the element name. It is
/// subsequently quoted by `xpath_name_test` rather than interpreted as XPath.
fn parse_segment(segment: &str) -> (&str, Option<usize>) {
    if let Some(bracket_start) = segment.rfind('[') {
        if segment.ends_with(']') {
            let role = &segment[..bracket_start];
            let idx_str = &segment[bracket_start + 1..segment.len() - 1];
            if let Ok(idx) = idx_str.parse::<usize>() {
                if idx.checked_add(1).is_some() {
                    return (role, Some(idx));
                }
            }
        }
    }
    (segment, None)
}

// ---------------------------------------------------------------------------
// Key combination parsing
// ---------------------------------------------------------------------------

/// Unicode code points for W3C WebDriver special keys.
/// See: <https://www.w3.org/TR/webdriver/#keyboard-actions>
mod w3c_keys {
    pub const NULL: char = '\u{E000}';
    pub const CANCEL: char = '\u{E001}';
    pub const HELP: char = '\u{E002}';
    pub const BACKSPACE: char = '\u{E003}';
    pub const TAB: char = '\u{E004}';
    pub const CLEAR: char = '\u{E005}';
    pub const RETURN: char = '\u{E006}';
    pub const ENTER: char = '\u{E007}';
    pub const SHIFT: char = '\u{E008}';
    pub const CONTROL: char = '\u{E009}';
    pub const ALT: char = '\u{E00A}';
    pub const PAUSE: char = '\u{E00B}';
    pub const ESCAPE: char = '\u{E00C}';
    pub const SPACE: char = '\u{E00D}';
    pub const PAGE_UP: char = '\u{E00E}';
    pub const PAGE_DOWN: char = '\u{E00F}';
    pub const END: char = '\u{E010}';
    pub const HOME: char = '\u{E011}';
    pub const LEFT: char = '\u{E012}';
    pub const UP: char = '\u{E013}';
    pub const RIGHT: char = '\u{E014}';
    pub const DOWN: char = '\u{E015}';
    pub const INSERT: char = '\u{E016}';
    pub const DELETE: char = '\u{E017}';
    pub const F1: char = '\u{E031}';
    pub const F2: char = '\u{E032}';
    pub const F3: char = '\u{E033}';
    pub const F4: char = '\u{E034}';
    pub const F5: char = '\u{E035}';
    pub const F6: char = '\u{E036}';
    pub const F7: char = '\u{E037}';
    pub const F8: char = '\u{E038}';
    pub const F9: char = '\u{E039}';
    pub const F10: char = '\u{E03A}';
    pub const F11: char = '\u{E03B}';
    pub const F12: char = '\u{E03C}';
    pub const META: char = '\u{E03D}';
}

/// Parse a key name into its W3C WebDriver Unicode code point.
///
/// Returns `None` for literal single characters (which are sent as-is).
pub(crate) fn parse_key_name(name: &str) -> Option<char> {
    match name.to_lowercase().as_str() {
        "null" => Some(w3c_keys::NULL),
        "cancel" => Some(w3c_keys::CANCEL),
        "help" => Some(w3c_keys::HELP),
        "backspace" | "back_space" => Some(w3c_keys::BACKSPACE),
        "tab" => Some(w3c_keys::TAB),
        "clear" => Some(w3c_keys::CLEAR),
        "return" => Some(w3c_keys::RETURN),
        "enter" => Some(w3c_keys::ENTER),
        "shift" => Some(w3c_keys::SHIFT),
        "control" | "ctrl" => Some(w3c_keys::CONTROL),
        "alt" => Some(w3c_keys::ALT),
        "pause" => Some(w3c_keys::PAUSE),
        "escape" | "esc" => Some(w3c_keys::ESCAPE),
        "space" => Some(w3c_keys::SPACE),
        "pageup" | "page_up" => Some(w3c_keys::PAGE_UP),
        "pagedown" | "page_down" => Some(w3c_keys::PAGE_DOWN),
        "end" => Some(w3c_keys::END),
        "home" => Some(w3c_keys::HOME),
        "left" | "arrowleft" => Some(w3c_keys::LEFT),
        "up" | "arrowup" => Some(w3c_keys::UP),
        "right" | "arrowright" => Some(w3c_keys::RIGHT),
        "down" | "arrowdown" => Some(w3c_keys::DOWN),
        "insert" => Some(w3c_keys::INSERT),
        "delete" => Some(w3c_keys::DELETE),
        "f1" => Some(w3c_keys::F1),
        "f2" => Some(w3c_keys::F2),
        "f3" => Some(w3c_keys::F3),
        "f4" => Some(w3c_keys::F4),
        "f5" => Some(w3c_keys::F5),
        "f6" => Some(w3c_keys::F6),
        "f7" => Some(w3c_keys::F7),
        "f8" => Some(w3c_keys::F8),
        "f9" => Some(w3c_keys::F9),
        "f10" => Some(w3c_keys::F10),
        "f11" => Some(w3c_keys::F11),
        "f12" => Some(w3c_keys::F12),
        "meta" | "command" | "cmd" | "super" | "win" => Some(w3c_keys::META),
        _ => None,
    }
}

/// Parse a key combination string like "ctrl+s" into a sequence of
/// (modifier_down, key, modifier_up) W3C Actions.
///
/// Returns a list of `(key_char, is_modifier)` pairs in press order.
/// Modifiers should be held down while the final key is pressed.
pub(crate) fn parse_key_combo(combo: &str) -> Vec<(char, bool)> {
    let parts: Vec<&str> = combo.split('+').collect();
    let mut result = Vec::new();

    for (i, part) in parts.iter().enumerate() {
        let part = part.trim();
        let is_last = i == parts.len() - 1;

        if let Some(key_char) = parse_key_name(part) {
            let is_modifier = !is_last
                && matches!(
                    part.to_lowercase().as_str(),
                    "ctrl"
                        | "control"
                        | "shift"
                        | "alt"
                        | "meta"
                        | "command"
                        | "cmd"
                        | "super"
                        | "win"
                );
            result.push((key_char, is_modifier));
        } else if part.len() == 1 {
            // Single literal character
            result.push((part.chars().next().unwrap(), false));
        } else {
            // Unknown key name — try to send as literal text
            for c in part.chars() {
                result.push((c, false));
            }
        }
    }

    result
}

/// Build a W3C Actions JSON payload for a key combination.
pub(crate) fn build_key_actions_payload(combo: &str) -> serde_json::Value {
    let keys = parse_key_combo(combo);
    let mut actions = Vec::new();

    // Press modifiers first
    for &(key_char, is_modifier) in &keys {
        if is_modifier {
            actions.push(serde_json::json!({
                "type": "keyDown",
                "value": key_char.to_string(),
            }));
        }
    }

    // Press non-modifier keys
    for &(key_char, is_modifier) in &keys {
        if !is_modifier {
            actions.push(serde_json::json!({
                "type": "keyDown",
                "value": key_char.to_string(),
            }));
            actions.push(serde_json::json!({
                "type": "keyUp",
                "value": key_char.to_string(),
            }));
        }
    }

    // Release modifiers in reverse order
    for &(key_char, is_modifier) in keys.iter().rev() {
        if is_modifier {
            actions.push(serde_json::json!({
                "type": "keyUp",
                "value": key_char.to_string(),
            }));
        }
    }

    serde_json::json!({
        "actions": [{
            "type": "key",
            "id": "keyboard",
            "actions": actions,
        }]
    })
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl DoActionArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop_do_action is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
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
        if let Err(error) = super::session::ensure_managed_sway_accepts_input(&target.entity) {
            return finish_input_preflight_error(
                self.json,
                &target.entity.id,
                "desktop_type",
                "tree.write",
                "TYPE_FAILED",
                error,
            );
        }
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let result = async {
            // Find the element by path using XPath
            let xpath = path_to_xpath(&self.path);
            let element_id = client.find_element_by_xpath(&webdriver_session_id, &xpath).await?;

            // Perform the action
            match self.action.to_lowercase().as_str() {
                "click" => {
                    client.click_element(&webdriver_session_id, &element_id).await?;
                }
                "set_value" | "setvalue" | "set-value" => {
                    let value = self
                        .value
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("set_value action requires --value"))?;
                    match client
                        .send_keys_to_element(&webdriver_session_id, &element_id, value)
                        .await
                    {
                        Err(error) if should_use_atspi_focus_fallback(&error) => {
                            set_value_with_atspi_focus(&target, &element_id, value).map_err(
                                |fallback_error| {
                                    anyhow::anyhow!(
                                        "{error}; AT-SPI component-focus fallback also failed: {fallback_error}"
                                    )
                                },
                            )?;
                        }
                        result => result?,
                    }
                }
                action => {
                    // Try a generic click for activate, select, etc.
                    // Many AT-SPI actions map to click in WebDriver.
                    client.click_element(&webdriver_session_id, &element_id).await.map_err(
                        |e| {
                            anyhow::anyhow!(
                                "Action '{}' failed (attempted via click): {}",
                                action,
                                e
                            )
                        },
                    )?;
                }
            }

            Ok::<_, anyhow::Error>(())
        }
        .await;

        let _ = client.delete_session(&webdriver_session_id).await;

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_do_action".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "path": self.path,
                            "action": self.action,
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!("Action '{}' performed on '{}'.", self.action, self.path);
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_do_action".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "tree.write".into(),
                            code: "ACTION_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Re-read the tree and verify the element path".into(),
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

impl FocusArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop_focus is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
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
        if let Err(error) = super::session::ensure_managed_sway_accepts_input(&target.entity) {
            return finish_input_preflight_error(
                self.json,
                &target.entity.id,
                "desktop_focus",
                "tree.write",
                "FOCUS_FAILED",
                error,
            );
        }
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let result = async {
            let xpath = path_to_xpath(&self.path);
            let element_id = client.find_element_by_xpath(&webdriver_session_id, &xpath).await?;
            // WebDriver focuses an element on click
            client.click_element(&webdriver_session_id, &element_id).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;

        let _ = client.delete_session(&webdriver_session_id).await;

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_focus".into(),
                        success: true,
                        data: Some(serde_json::json!({ "path": self.path })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!("Focused element at '{}'.", self.path);
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_focus".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "tree.write".into(),
                            code: "FOCUS_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Re-read the tree and verify the element path".into(),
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

impl TypeArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop_type is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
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
        if let Err(error) = super::session::ensure_managed_sway_accepts_input(&target.entity) {
            return finish_input_preflight_error(
                self.json,
                &target.entity.id,
                "desktop_type",
                "tree.write",
                "TYPE_FAILED",
                error,
            );
        }
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let result = client.send_keys(&webdriver_session_id, &self.text).await;

        let _ = client.delete_session(&webdriver_session_id).await;

        let result = match result {
            Err(error) if should_try_wayland_key_fallback(&error) => {
                wtype_text(&target, &self.text).map_err(|fallback_error| {
                    anyhow::anyhow!("{error}; wtype fallback also failed: {fallback_error}")
                })
            }
            other => other,
        };

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_type".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "text": self.text,
                        })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!("Typed '{}' at current focus.", self.text);
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_type".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "tree.write".into(),
                            code: "TYPE_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Ensure an element is focused before typing".into(),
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

impl KeyArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop_key is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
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
        if let Err(error) = super::session::ensure_managed_sway_accepts_input(&target.entity) {
            return finish_input_preflight_error(
                self.json,
                &target.entity.id,
                "desktop_key",
                "tree.write",
                "KEY_FAILED",
                error,
            );
        }
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let payload = build_key_actions_payload(&self.key);
        let result = client.perform_actions(&webdriver_session_id, &payload).await;

        let _ = client.delete_session(&webdriver_session_id).await;

        let result = match result {
            Err(error) if should_try_wayland_key_fallback(&error) => wtype_key(&target, &self.key)
                .map_err(|fallback_error| {
                    anyhow::anyhow!("{error}; wtype fallback also failed: {fallback_error}")
                }),
            other => other,
        };

        match result {
            Ok(()) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_key".into(),
                        success: true,
                        data: Some(serde_json::json!({ "key": self.key })),
                        error: None,
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                } else {
                    println!("Pressed key '{}'.", self.key);
                }
                Ok(())
            }
            Err(e) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_key".into(),
                        success: false,
                        data: None,
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: String::new(),
                            source: "appium".into(),
                            capability: "tree.write".into(),
                            code: "KEY_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Verify the key name is valid".into(),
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
fn should_try_wayland_key_fallback(error: &anyhow::Error) -> bool {
    error.to_string().contains("actions only work with nested kwin")
}

#[cfg(target_os = "linux")]
fn finish_input_preflight_error(
    json: bool,
    session_id: &str,
    command: &str,
    capability: &str,
    code: &str,
    error: anyhow::Error,
) -> Result<()> {
    if json {
        let dr = ah_domain_types::desktop_protocol::DesktopResult {
            session_id: session_id.to_string(),
            command: command.to_string(),
            success: false,
            data: None,
            error: Some(ah_domain_types::desktop_protocol::DesktopError {
                session_id: session_id.to_string(),
                source: "sway".into(),
                capability: capability.into(),
                code: code.into(),
                message: error.to_string(),
                recovery_hint: "Start the managed desktop session with Sway seat0 or use ah browser for browser-only automation".into(),
            }),
        };
        println!("{}", serde_json::to_string_pretty(&dr)?);
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(target_os = "linux")]
fn wtype_text(target: &super::session::DesktopTargetSession, text: &str) -> Result<()> {
    let mut cmd = std::process::Command::new("wtype");
    apply_wayland_input_environment(target, &mut cmd)?;
    cmd.arg("--").arg(text);
    run_input_command(cmd, "wtype text")
}

#[cfg(target_os = "linux")]
fn should_use_atspi_focus_fallback(error: &anyhow::Error) -> bool {
    // selenium-webdriver-at-spi falls back from EditableText to a non-standard
    // `SetFocus` action. Chromium exposes the standard Component.GrabFocus
    // method instead, so this exact driver diagnostic is recoverable.
    error.to_string().contains("actions list didn't contain SetFocus")
}

#[cfg(target_os = "linux")]
fn set_value_with_atspi_focus(
    target: &super::session::DesktopTargetSession,
    element_id: &str,
    text: &str,
) -> Result<()> {
    let object_path = webdriver_atspi_object_path(element_id)?;
    let metadata = super::session::load_metadata(&target.entity.id)?.ok_or_else(|| {
        anyhow::anyhow!("missing desktop session metadata for {}", target.entity.id)
    })?;
    let session_bus = metadata.accessibility_handle.trim();
    validate_local_dbus_address(session_bus, "managed desktop D-Bus")?;
    let atspi_bus = query_atspi_bus_address(session_bus)?;
    focus_atspi_component(&atspi_bus, &object_path)?;

    // Give Chromium's renderer event loop time to observe GrabFocus before the
    // virtual keyboard appears. The leading Left key also primes headless Sway:
    // its first key event may create the virtual device and be discarded, and
    // Left is harmless because Ctrl+A immediately replaces the selection.
    std::thread::sleep(std::time::Duration::from_millis(100));
    wtype_replace_text(target, text)
}

#[cfg(target_os = "linux")]
fn webdriver_atspi_object_path(element_id: &str) -> Result<String> {
    const PREFIX: &str = "-org-a11y-atspi-accessible-";
    let object_id = element_id
        .strip_prefix(PREFIX)
        .ok_or_else(|| anyhow::anyhow!("WebDriver returned an unsupported AT-SPI element ID"))?;
    if object_id.is_empty() || !object_id.bytes().all(|byte| byte.is_ascii_digit()) {
        anyhow::bail!("WebDriver returned a malformed AT-SPI element ID");
    }
    Ok(format!("/org/a11y/atspi/accessible/{object_id}"))
}

#[cfg(target_os = "linux")]
fn query_atspi_bus_address(session_bus: &str) -> Result<String> {
    let output = run_dbus_send(
        session_bus,
        &[
            "--dest=org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Bus.GetAddress",
        ],
    )
    .context("query org.a11y.Bus.GetAddress")?;
    let address = std::str::from_utf8(&output.stdout)
        .context("org.a11y.Bus.GetAddress returned non-UTF-8 output")?
        .trim();
    validate_local_dbus_address(address, "AT-SPI")?;
    Ok(address.to_string())
}

#[cfg(target_os = "linux")]
fn focus_atspi_component(atspi_bus: &str, object_path: &str) -> Result<()> {
    let output = run_dbus_send(
        atspi_bus,
        &[
            "--dest=org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.ListNames",
        ],
    )
    .context("list AT-SPI bus names")?;
    let names = std::str::from_utf8(&output.stdout)
        .context("AT-SPI ListNames returned non-UTF-8 output")?
        .split_whitespace()
        .filter(|token| is_unique_dbus_name(token));

    let mut attempted = 0_usize;
    for name in names {
        attempted += 1;
        let destination = format!("--dest={name}");
        let Ok(output) = run_dbus_send(
            atspi_bus,
            &[
                destination.as_str(),
                object_path,
                "org.a11y.atspi.Component.GrabFocus",
            ],
        ) else {
            continue;
        };
        if std::str::from_utf8(&output.stdout)
            .is_ok_and(|reply| reply.split_whitespace().eq(["boolean", "true"]))
        {
            return Ok(());
        }
    }

    anyhow::bail!(
        "no AT-SPI application accepted Component.GrabFocus for {object_path} ({attempted} bus names tried)"
    )
}

#[cfg(target_os = "linux")]
fn is_unique_dbus_name(value: &str) -> bool {
    let Some(value) = value.strip_prefix(':') else {
        return false;
    };
    value.split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

#[cfg(target_os = "linux")]
fn validate_local_dbus_address(address: &str, label: &str) -> Result<()> {
    let endpoint = address
        .strip_prefix("unix:path=")
        .or_else(|| address.strip_prefix("unix:abstract="))
        .and_then(|properties| properties.split(',').next())
        .filter(|endpoint| !endpoint.is_empty());
    if endpoint.is_none()
        || address.contains(';')
        || address.chars().any(char::is_whitespace)
        || address.chars().any(char::is_control)
    {
        anyhow::bail!("{label} returned an invalid private Unix D-Bus address");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_dbus_send(bus: &str, args: &[&str]) -> Result<std::process::Output> {
    use std::process::Stdio;
    use std::time::Duration;
    use wait_timeout::ChildExt;

    let mut child = std::process::Command::new("dbus-send")
        .arg(format!("--bus={bus}"))
        .arg("--print-reply=literal")
        .arg("--reply-timeout=750")
        .args(args)
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .env_remove("AT_SPI_BUS_ADDRESS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run dbus-send")?;
    if child
        .wait_timeout(Duration::from_secs(1))
        .context("wait for dbus-send")?
        .is_none()
    {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::bail!("dbus-send timed out");
    }
    let output = child.wait_with_output().context("collect dbus-send output")?;
    if !output.status.success() {
        anyhow::bail!(
            "dbus-send exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

#[cfg(target_os = "linux")]
fn wtype_replace_text(target: &super::session::DesktopTargetSession, text: &str) -> Result<()> {
    let mut cmd = std::process::Command::new("wtype");
    apply_wayland_input_environment(target, &mut cmd)?;
    cmd.args(["-k", "Left", "-M", "ctrl", "-k", "a", "-m", "ctrl"]);
    if text.is_empty() {
        cmd.args(["-k", "BackSpace"]);
    } else {
        cmd.arg("--").arg(text);
    }
    run_input_command(cmd, "wtype replace text")
}

#[cfg(target_os = "linux")]
fn wtype_key(target: &super::session::DesktopTargetSession, key: &str) -> Result<()> {
    let mut cmd = std::process::Command::new("wtype");
    apply_wayland_input_environment(target, &mut cmd)?;
    cmd.args(wtype_args_for_key_combo(key)?);
    run_input_command(cmd, "wtype key")
}

#[cfg(target_os = "linux")]
fn apply_wayland_input_environment(
    target: &super::session::DesktopTargetSession,
    cmd: &mut std::process::Command,
) -> Result<()> {
    if target.is_mock() {
        return Ok(());
    }

    let metadata = super::session::load_metadata(&target.entity.id)?.ok_or_else(|| {
        anyhow::anyhow!("missing desktop session metadata for {}", target.entity.id)
    })?;
    let display_handle = metadata.display_handle.trim();
    if display_handle.is_empty() || display_handle == "unknown-display" {
        anyhow::bail!("desktop session {} has no display handle", target.entity.id);
    }
    if display_handle.starts_with(':') {
        anyhow::bail!(
            "wtype fallback requires a Wayland display, but session {} is on {display_handle}",
            target.entity.id
        );
    }

    cmd.env("WAYLAND_DISPLAY", display_handle)
        .env("XDG_SESSION_TYPE", "wayland")
        .env_remove("DISPLAY");

    let accessibility_handle = metadata.accessibility_handle.trim();
    if !accessibility_handle.is_empty() && accessibility_handle != "unknown-dbus" {
        cmd.env("DBUS_SESSION_BUS_ADDRESS", accessibility_handle);
    }
    cmd.env_remove("NO_AT_BRIDGE");
    cmd.env_remove("GTK_A11Y");
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_input_command(mut cmd: std::process::Command, label: &str) -> Result<()> {
    let output = cmd.output().with_context(|| format!("run {label}"))?;
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "{label} exited with {}: {}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[cfg(target_os = "linux")]
fn wtype_args_for_key_combo(combo: &str) -> Result<Vec<String>> {
    let parts: Vec<&str> =
        combo.split('+').map(str::trim).filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        anyhow::bail!("empty key combination");
    }

    let mut args = Vec::new();
    let mut modifiers = Vec::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        let modifier = wtype_modifier_name(part).ok_or_else(|| {
            anyhow::anyhow!("unsupported wtype modifier in key combination: {part}")
        })?;
        args.push("-M".to_string());
        args.push(modifier.to_string());
        modifiers.push(modifier);
    }

    let key = parts[parts.len() - 1];
    let key =
        wtype_key_name(key).ok_or_else(|| anyhow::anyhow!("unsupported wtype key name: {key}"))?;
    args.push("-k".to_string());
    args.push(key.to_string());

    for modifier in modifiers.into_iter().rev() {
        args.push("-m".to_string());
        args.push(modifier.to_string());
    }

    Ok(args)
}

#[cfg(target_os = "linux")]
fn wtype_modifier_name(name: &str) -> Option<&'static str> {
    match name.to_lowercase().as_str() {
        "ctrl" | "control" => Some("ctrl"),
        "shift" => Some("shift"),
        "alt" => Some("alt"),
        "altgr" => Some("altgr"),
        "meta" | "command" | "cmd" | "super" | "win" | "logo" => Some("logo"),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn wtype_key_name(name: &str) -> Option<String> {
    if name.chars().count() == 1 {
        return Some(name.to_string());
    }
    let key = match name.to_lowercase().as_str() {
        "backspace" | "back_space" => "BackSpace",
        "tab" => "Tab",
        "return" | "enter" => "Return",
        "escape" | "esc" => "Escape",
        "space" => "space",
        "pageup" | "page_up" => "Page_Up",
        "pagedown" | "page_down" => "Page_Down",
        "end" => "End",
        "home" => "Home",
        "left" | "arrowleft" => "Left",
        "up" | "arrowup" => "Up",
        "right" | "arrowright" => "Right",
        "down" | "arrowdown" => "Down",
        "insert" => "Insert",
        "delete" => "Delete",
        "f1" => "F1",
        "f2" => "F2",
        "f3" => "F3",
        "f4" => "F4",
        "f5" => "F5",
        "f6" => "F6",
        "f7" => "F7",
        "f8" => "F8",
        "f9" => "F9",
        "f10" => "F10",
        "f11" => "F11",
        "f12" => "F12",
        _ => return None,
    };
    Some(key.to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static PATH_LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn path_test_log(test_name: &str, diagnostics: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("desktop-actions");
        fs::create_dir_all(&log_dir).expect("create desktop action test log directory");
        let ordinal = PATH_LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let log_path = log_dir.join(format!("{test_name}-{}-{ordinal}.log", std::process::id()));
        fs::write(&log_path, diagnostics).expect("write desktop action test log");
        log_path
    }

    fn log_context(log_path: &std::path::Path) -> String {
        format!(
            "log={} size={} bytes",
            log_path.display(),
            fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0)
        )
    }

    fn assert_xpath_cases(test_name: &str, cases: &[(&str, &str)]) {
        let actual: Vec<(&str, String)> =
            cases.iter().map(|(path, _)| (*path, path_to_xpath(path))).collect();
        let diagnostics = actual
            .iter()
            .zip(cases)
            .map(|((path, actual), (_, expected))| {
                format!("path={path:?}\nexpected={expected:?}\nactual={actual:?}\n")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let log_path = path_test_log(test_name, &diagnostics);

        for ((path, actual), (_, expected)) in actual.iter().zip(cases) {
            assert_eq!(
                actual,
                expected,
                "path {path:?} converted incorrectly; {}",
                log_context(&log_path)
            );
        }
    }

    // ---- path_to_xpath ----

    #[test]
    fn test_path_to_xpath_preserves_omitted_ancestor_indices() {
        assert_xpath_cases(
            "test_path_to_xpath_preserves_omitted_ancestor_indices",
            &[
                ("/application/frame", "/application/frame"),
                (
                    "/desktop_frame/application/frame[0]/entry[12]",
                    "/desktop_frame/application/frame[1]/entry[13]",
                ),
                ("/app/frame[2]/text[1]", "/app/frame[3]/text[2]"),
            ],
        );
    }

    #[test]
    fn test_path_to_xpath_handles_xml_and_quoted_names_without_xpath_injection() {
        assert_xpath_cases(
            "test_path_to_xpath_handles_xml_and_quoted_names_without_xpath_injection",
            &[
                (
                    "/document_web/menu-item[0]/entry[12]",
                    "/document_web/menu-item[1]/entry[13]",
                ),
                (
                    "/application/push button[0]",
                    "/application/*[name()='push button'][1]",
                ),
                (
                    "/application/namespace:entry[0]",
                    "/application/*[name()='namespace:entry'][1]",
                ),
                (
                    "/entry[0 or @name='Admin']",
                    "/*[name()=\"entry[0 or @name='Admin']\"]",
                ),
            ],
        );
    }

    #[test]
    fn test_xpath_string_literal_quotes_single_and_double_quotes() {
        let value = "say'\"hello";
        let actual = xpath_string_literal(value);
        let expected = r#"concat('say',"'",'"hello')"#;
        let log_path = path_test_log(
            "test_xpath_string_literal_quotes_single_and_double_quotes",
            &format!("value={value:?}\nexpected={expected:?}\nactual={actual:?}\n"),
        );
        assert_eq!(actual, expected, "{}", log_context(&log_path));
    }

    #[test]
    fn test_path_to_xpath_empty() {
        assert_xpath_cases("test_path_to_xpath_empty", &[("/", "//*"), ("", "//*")]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_parsed_nested_tree_path_round_trips_to_xpath() {
        let source = r#"<desktop_frame name="main">
            <application name="Chromium">
                <frame name="Agent Harbor">
                    <panel name="Task form">
                        <entry name="Title"/>
                        <entry name="Task description"/>
                    </panel>
                </frame>
            </application>
        </desktop_frame>"#;
        let tree =
            super::super::tree::parse_atspi_source(source, 10).expect("parse nested AT-SPI source");
        let entry = &tree.children[0].children[0].children[0].children[1];
        let xpath = path_to_xpath(&entry.path);
        let expected_path = "/desktop_frame/application/frame/panel/entry[1]";
        let expected_xpath = "/desktop_frame/application/frame/panel/entry[2]";
        let diagnostics = format!(
            "source:\n{source}\n\nparsed_tree:\n{}\n\nentry_path={}\nxpath={}\n",
            serde_json::to_string_pretty(&tree).expect("serialize parsed tree"),
            entry.path,
            xpath
        );
        let log_path = path_test_log(
            "test_parsed_nested_tree_path_round_trips_to_xpath",
            &diagnostics,
        );

        assert_eq!(
            entry.path,
            expected_path,
            "parser path contract changed; {}",
            log_context(&log_path)
        );
        assert_eq!(
            xpath,
            expected_xpath,
            "parsed path did not round-trip to the equivalent XPath; {}",
            log_context(&log_path)
        );
    }

    // ---- parse_segment ----

    #[test]
    fn test_parse_segment_with_index() {
        let actual = [parse_segment("push button[0]"), parse_segment("text[37]")];
        let expected = [("push button", Some(0)), ("text", Some(37))];
        let log_path = path_test_log(
            "test_parse_segment_with_index",
            &format!("expected={expected:?}\nactual={actual:?}\n"),
        );
        assert_eq!(actual, expected, "{}", log_context(&log_path));
    }

    #[test]
    fn test_parse_segment_distinguishes_omitted_and_malformed_indices() {
        let overflow = format!("entry[{}]", usize::MAX);
        let actual = [
            parse_segment("frame"),
            parse_segment("entry[]"),
            parse_segment("entry[not-a-number]"),
            parse_segment(&overflow),
        ];
        let expected = [
            ("frame", None),
            ("entry[]", None),
            ("entry[not-a-number]", None),
            (overflow.as_str(), None),
        ];
        let log_path = path_test_log(
            "test_parse_segment_distinguishes_omitted_and_malformed_indices",
            &format!("expected={expected:?}\nactual={actual:?}\n"),
        );
        assert_eq!(actual, expected, "{}", log_context(&log_path));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_webdriver_atspi_object_path_rejects_malformed_ids() {
        let valid = webdriver_atspi_object_path("-org-a11y-atspi-accessible-266");
        let invalid = [
            webdriver_atspi_object_path("task-description"),
            webdriver_atspi_object_path("-org-a11y-atspi-accessible-"),
            webdriver_atspi_object_path("-org-a11y-atspi-accessible-../../bus"),
        ];
        let log_path = path_test_log(
            "test_webdriver_atspi_object_path_rejects_malformed_ids",
            &format!("valid={valid:?}\ninvalid={invalid:?}\n"),
        );
        assert_eq!(
            valid.expect("valid packaged-driver ID"),
            "/org/a11y/atspi/accessible/266",
            "{}",
            log_context(&log_path)
        );
        assert!(
            invalid.iter().all(Result::is_err),
            "malformed IDs must not become D-Bus object paths; {}",
            log_context(&log_path)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_atspi_fallback_rejects_remote_buses_and_malformed_unique_names() {
        let addresses = [
            ("unix:path=/run/user/1000/at-spi/bus,guid=abc", true),
            ("unix:abstract=/tmp/at-spi", true),
            ("tcp:host=attacker.example", false),
            ("unix:path=/tmp/good;tcp:host=attacker.example", false),
            ("unix:path=/tmp/with space", false),
        ];
        let address_results = addresses
            .iter()
            .map(|(address, _)| validate_local_dbus_address(address, "test").is_ok())
            .collect::<Vec<_>>();
        let names = [
            (":1.2", true),
            (":app_1.worker-2", true),
            ("org.example.App", false),
            (":1", true),
            (":1..2", false),
            (":1/2", false),
        ];
        let name_results =
            names.iter().map(|(name, _)| is_unique_dbus_name(name)).collect::<Vec<_>>();
        let log_path = path_test_log(
            "test_atspi_fallback_rejects_remote_buses_and_malformed_unique_names",
            &format!(
                "addresses={addresses:?}\naddress_results={address_results:?}\nnames={names:?}\nname_results={name_results:?}\n"
            ),
        );
        assert_eq!(
            address_results,
            addresses.iter().map(|(_, expected)| *expected).collect::<Vec<_>>(),
            "{}",
            log_context(&log_path)
        );
        assert_eq!(
            name_results,
            names.iter().map(|(_, expected)| *expected).collect::<Vec<_>>(),
            "{}",
            log_context(&log_path)
        );
    }

    // ---- parse_key_name ----

    #[test]
    fn test_parse_key_name_known() {
        assert_eq!(parse_key_name("ctrl"), Some(w3c_keys::CONTROL));
        assert_eq!(parse_key_name("Control"), Some(w3c_keys::CONTROL));
        assert_eq!(parse_key_name("shift"), Some(w3c_keys::SHIFT));
        assert_eq!(parse_key_name("alt"), Some(w3c_keys::ALT));
        assert_eq!(parse_key_name("Tab"), Some(w3c_keys::TAB));
        assert_eq!(parse_key_name("Return"), Some(w3c_keys::RETURN));
        assert_eq!(parse_key_name("Enter"), Some(w3c_keys::ENTER));
        assert_eq!(parse_key_name("Escape"), Some(w3c_keys::ESCAPE));
        assert_eq!(parse_key_name("F1"), Some(w3c_keys::F1));
        assert_eq!(parse_key_name("f12"), Some(w3c_keys::F12));
        assert_eq!(parse_key_name("meta"), Some(w3c_keys::META));
        assert_eq!(parse_key_name("super"), Some(w3c_keys::META));
    }

    #[test]
    fn test_parse_key_name_unknown() {
        assert_eq!(parse_key_name("x"), None);
        assert_eq!(parse_key_name("unknown"), None);
    }

    // ---- parse_key_combo ----

    #[test]
    fn test_parse_key_combo_single() {
        let keys = parse_key_combo("Return");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0], (w3c_keys::RETURN, false));
    }

    #[test]
    fn test_parse_key_combo_ctrl_s() {
        let keys = parse_key_combo("ctrl+s");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], (w3c_keys::CONTROL, true));
        assert_eq!(keys[1], ('s', false));
    }

    #[test]
    fn test_parse_key_combo_ctrl_shift_a() {
        let keys = parse_key_combo("ctrl+shift+a");
        assert_eq!(keys.len(), 3);
        assert_eq!(keys[0], (w3c_keys::CONTROL, true));
        assert_eq!(keys[1], (w3c_keys::SHIFT, true));
        assert_eq!(keys[2], ('a', false));
    }

    #[test]
    fn test_parse_key_combo_alt_f4() {
        let keys = parse_key_combo("alt+F4");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], (w3c_keys::ALT, true));
        assert_eq!(keys[1], (w3c_keys::F4, false));
    }

    // ---- build_key_actions_payload ----

    #[test]
    fn test_build_key_actions_payload_structure() {
        let payload = build_key_actions_payload("ctrl+s");
        let actions_arr = payload["actions"].as_array().unwrap();
        assert_eq!(actions_arr.len(), 1);

        let keyboard = &actions_arr[0];
        assert_eq!(keyboard["type"], "key");
        assert_eq!(keyboard["id"], "keyboard");

        let key_actions = keyboard["actions"].as_array().unwrap();
        // ctrl down, s down, s up, ctrl up = 4 actions
        assert_eq!(key_actions.len(), 4);
        assert_eq!(key_actions[0]["type"], "keyDown");
        assert_eq!(key_actions[1]["type"], "keyDown");
        assert_eq!(key_actions[2]["type"], "keyUp");
        assert_eq!(key_actions[3]["type"], "keyUp");
    }

    #[test]
    fn test_build_key_actions_payload_single_key() {
        let payload = build_key_actions_payload("Tab");
        let key_actions = payload["actions"][0]["actions"].as_array().unwrap();
        // Tab down, Tab up = 2 actions
        assert_eq!(key_actions.len(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_wtype_args_for_key_combo_ctrl_s() {
        assert_eq!(
            wtype_args_for_key_combo("ctrl+s").unwrap(),
            vec!["-M", "ctrl", "-k", "s", "-m", "ctrl"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_wtype_args_for_key_combo_ctrl_shift_tab() {
        assert_eq!(
            wtype_args_for_key_combo("ctrl+shift+Tab").unwrap(),
            vec![
                "-M", "ctrl", "-M", "shift", "-k", "Tab", "-m", "shift", "-m", "ctrl"
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_wtype_args_for_key_combo_rejects_non_modifier_prefix() {
        let error = wtype_args_for_key_combo("x+y").unwrap_err().to_string();
        assert!(
            error.contains("unsupported wtype modifier"),
            "unexpected error: {error}"
        );
    }
}
