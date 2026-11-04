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

/// Invoke an accessibility action on an element (click, activate, set_value, clear, etc.)
#[derive(Args, Clone, Debug)]
pub struct DoActionArgs {
    /// Element path (e.g., "/app/frame[0]/push button[0]")
    pub path: String,

    /// Action to invoke (click, activate, set_value, clear, select, expand, scroll)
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

/// Emit a success result for a local-session action.
///
/// The Linux path reports through the Appium session id; local-session runs
/// have no such id, so they report `local` — the field stays populated so
/// downstream JSON consumers do not have to special-case a platform.
/// Platform-neutral: the daemon-routed path reports through it on every platform.
pub(crate) fn report_local_ok(command: &str, json: bool, summary: &str) -> anyhow::Result<()> {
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

impl DoActionArgs {
    /// Report a successful local-session action in the caller's chosen format.
    #[cfg(target_os = "macos")]
    fn report_ok(&self, summary: &str) -> Result<()> {
        report_local_ok("desktop_do_action", self.json, summary)
    }

    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_action(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon performs the accessibility action under its
        // own grant. The value is typed text for the audit log, so only its
        // length is recorded there.
        if super::daemon_input::routed() {
            super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Action {
                target: ah_core::desktop_input::Target {
                    session: self.session.clone(),
                    force_new: self.new_session,
                    endpoint: self.endpoint.clone(),
                },
                app: self.app.clone(),
                path: self.path.clone(),
                action: self.action.clone(),
                value: self.value.clone(),
            })
            .await?;
            return report_local_ok(
                "desktop_do_action",
                self.json,
                &format!("performed {} on {}", self.action, self.path),
            );
        }
        #[cfg(target_os = "macos")]
        {
            super::provider::perform_action(
                self.session.as_deref(),
                self.new_session,
                &self.endpoint,
                self.app.as_deref(),
                &self.path,
                &self.action,
                self.value.as_deref(),
            )
            .await?;
            self.report_ok(&format!("performed {} on {}", self.action, self.path))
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
        let managed_sway = super::session::sway_ipc_socket_for_entity(&target.entity).is_some();
        let managed_pointer = if matches!(
            self.action.to_ascii_lowercase().as_str(),
            "set_value" | "setvalue" | "set-value" | "clear"
        ) {
            None
        } else {
            super::linux_pointer::ManagedPointerTarget::discover(&target.entity)?
        };
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let result = async {
            // Find the element by path using XPath
            let xpath = path_to_xpath(&self.path);
            let element_id = client.find_element_by_xpath(&webdriver_session_id, &xpath).await?;

            // Perform the action
            let injection_point = match self.action.to_lowercase().as_str() {
                "click" => {
                    click_element(
                        &client,
                        &webdriver_session_id,
                        &element_id,
                        managed_pointer.as_ref(),
                    )
                    .await?
                }
                "set_value" | "setvalue" | "set-value" => {
                    let value = self
                        .value
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("set_value action requires --value"))?;
                    client.send_keys_to_element(&webdriver_session_id, &element_id, value).await?;
                    None
                }
                "clear" => {
                    clear_element_via_webdriver(
                        target.endpoint(),
                        &webdriver_session_id,
                        &element_id,
                    )
                    .await?;
                    None
                }
                action => {
                    // Try a generic click for activate, select, etc.
                    // Many AT-SPI actions map to click in WebDriver.
                    click_element(
                        &client,
                        &webdriver_session_id,
                        &element_id,
                        managed_pointer.as_ref(),
                    )
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("Action '{}' failed (attempted via click): {}", action, e)
                    })?
                }
            };

            Ok::<_, anyhow::Error>(injection_point)
        }
        .await;

        let _ = client.delete_session(&webdriver_session_id).await;

        match result {
            Ok(injection_point) => {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_do_action".into(),
                        success: true,
                        data: Some(serde_json::json!({
                            "path": self.path,
                            "action": self.action,
                            "provider": if managed_pointer.is_some() { "wlrctl" } else { "appium" },
                            "injectionPoint": injection_point.map(|(x, y)| serde_json::json!({
                                "x": x,
                                "y": y,
                            })),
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
                            source: if managed_pointer.is_some() {
                                "wlrctl".into()
                            } else {
                                "appium".into()
                            },
                            capability: "tree.write".into(),
                            code: "ACTION_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Re-read the tree and verify the element path".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    if managed_sway { Err(e) } else { Ok(()) }
                } else {
                    Err(e)
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn click_element(
    client: &super::tree::appium_client::AppiumClient,
    webdriver_session_id: &str,
    element_id: &str,
    managed_pointer: Option<&super::linux_pointer::ManagedPointerTarget>,
) -> Result<Option<(f64, f64)>> {
    let Some(managed_pointer) = managed_pointer else {
        client.click_element(webdriver_session_id, element_id).await?;
        return Ok(None);
    };
    let rect = client.get_element_rect(webdriver_session_id, element_id).await?;
    let center = managed_pointer.element_center(rect)?;
    managed_pointer.click(center.0, center.1, "left", 1, None)?;
    Ok(Some(center))
}

#[cfg(target_os = "linux")]
async fn clear_element_via_webdriver(
    endpoint: &str,
    session_id: &str,
    element_id: &str,
) -> Result<()> {
    let url = format!(
        "{}/session/{}/element/{}/clear",
        endpoint.trim_end_matches('/'),
        session_id,
        element_id
    );
    let response = reqwest::Client::new()
        .post(url)
        .json(&serde_json::json!({}))
        .send()
        .await
        .context("clearing element")?;
    let status = response.status();
    if !status.is_success() {
        let body: serde_json::Value = response.json().await.unwrap_or_default();
        let message = body["value"]["message"].as_str().unwrap_or("clear failed");
        anyhow::bail!("Clear element failed (HTTP {status}): {message}");
    }
    Ok(())
}

impl FocusArgs {
    /// Report a successful local-session action in the caller's chosen format.
    #[cfg(target_os = "macos")]
    fn report_ok(&self, summary: &str) -> Result<()> {
        report_local_ok("desktop_focus", self.json, summary)
    }

    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_focus(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon moves keyboard focus under its own grant.
        if super::daemon_input::routed() {
            super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Focus {
                target: ah_core::desktop_input::Target {
                    session: self.session.clone(),
                    force_new: self.new_session,
                    endpoint: self.endpoint.clone(),
                },
                app: self.app.clone(),
                path: self.path.clone(),
            })
            .await?;
            return report_local_ok(
                "desktop_focus",
                self.json,
                &format!("focused {}", self.path),
            );
        }
        #[cfg(target_os = "macos")]
        {
            super::provider::focus_element(
                self.session.as_deref(),
                self.new_session,
                &self.endpoint,
                self.app.as_deref(),
                &self.path,
            )
            .await?;
            self.report_ok(&format!("focused {}", self.path))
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
        let managed_pointer = super::linux_pointer::ManagedPointerTarget::discover(&target.entity)?;
        let client = AppiumClient::new(target.endpoint());
        client.check_status().await?;
        let webdriver_session_id = client.create_session(self.app.as_deref()).await?;

        let result = async {
            let xpath = path_to_xpath(&self.path);
            let element_id = client.find_element_by_xpath(&webdriver_session_id, &xpath).await?;
            // Both supported providers focus an element as part of clicking it.
            click_element(
                &client,
                &webdriver_session_id,
                &element_id,
                managed_pointer.as_ref(),
            )
            .await?;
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
                            source: if managed_pointer.is_some() {
                                "wlrctl".into()
                            } else {
                                "appium".into()
                            },
                            capability: "tree.write".into(),
                            code: "FOCUS_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Re-read the tree and verify the element path".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    if managed_pointer.is_some() {
                        Err(e)
                    } else {
                        Ok(())
                    }
                } else {
                    Err(e)
                }
            }
        }
    }
}

impl TypeArgs {
    /// Report a successful local-session action in the caller's chosen format.
    #[cfg(target_os = "macos")]
    fn report_ok(&self, summary: &str) -> Result<()> {
        report_local_ok("desktop_type", self.json, summary)
    }

    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_type(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon types the text; only its length is ever
        // written to the audit log.
        if super::daemon_input::routed() {
            let message = super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Type {
                text: self.text.clone(),
                app: None,
            })
            .await?;
            return report_local_ok("desktop_type", self.json, &message);
        }
        #[cfg(target_os = "macos")]
        {
            super::provider::type_text(&self.text).await?;
            self.report_ok(&format!("typed {} character(s)", self.text.chars().count()))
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
        if let Err(error) =
            super::session::ensure_managed_sway_keyboard_accepts_input(&target.entity)
        {
            return finish_input_preflight_error(
                self.json,
                &target.entity.id,
                "desktop_type",
                "tree.write",
                "TYPE_FAILED",
                error,
            );
        }
        let managed_sway = super::session::sway_ipc_socket_for_entity(&target.entity).is_some();
        let result = if managed_sway {
            wtype_text(&target, &self.text)
        } else {
            let client = AppiumClient::new(target.endpoint());
            client.check_status().await?;
            let webdriver_session_id = client.create_session(self.app.as_deref()).await?;
            let result = client.send_keys(&webdriver_session_id, &self.text).await;
            let _ = client.delete_session(&webdriver_session_id).await;
            result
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
                            source: if managed_sway {
                                "wtype".into()
                            } else {
                                "appium".into()
                            },
                            capability: "tree.write".into(),
                            code: "TYPE_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Ensure an element is focused before typing".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    if managed_sway { Err(e) } else { Ok(()) }
                } else {
                    Err(e)
                }
            }
        }
    }
}

impl KeyArgs {
    /// Report a successful local-session action in the caller's chosen format.
    #[cfg(target_os = "macos")]
    fn report_ok(&self, summary: &str) -> Result<()> {
        report_local_ok("desktop_key", self.json, summary)
    }

    pub async fn run(self) -> Result<()> {
        // GuiAssert desktop substrate (GA3): an explicit selection routes this
        // verb through the binding and never falls back to the native path.
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate::run_key(&ga, &self).await;
        }
        // GA7 / DMI-AREQ1: the daemon presses the keys under Agent Harbor's grant.
        if super::daemon_input::routed() {
            let message = super::daemon_input::perform(ah_core::desktop_input::DesktopOp::Key {
                combo: self.key.clone(),
                app: None,
            })
            .await?;
            return report_local_ok("desktop_key", self.json, &message);
        }
        #[cfg(target_os = "macos")]
        {
            super::provider::press_key(&self.key).await?;
            self.report_ok(&format!("pressed {}", self.key))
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
        if let Err(error) =
            super::session::ensure_managed_sway_keyboard_accepts_input(&target.entity)
        {
            return finish_input_preflight_error(
                self.json,
                &target.entity.id,
                "desktop_key",
                "tree.write",
                "KEY_FAILED",
                error,
            );
        }
        let managed_sway = super::session::sway_ipc_socket_for_entity(&target.entity).is_some();
        let result = if managed_sway {
            wtype_key(&target, &self.key)
        } else {
            let client = AppiumClient::new(target.endpoint());
            client.check_status().await?;
            let webdriver_session_id = client.create_session(self.app.as_deref()).await?;
            let payload = build_key_actions_payload(&self.key);
            let result = client.perform_actions(&webdriver_session_id, &payload).await;
            let _ = client.delete_session(&webdriver_session_id).await;
            result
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
                            source: if managed_sway {
                                "wtype".into()
                            } else {
                                "appium".into()
                            },
                            capability: "tree.write".into(),
                            code: "KEY_FAILED".into(),
                            message: e.to_string(),
                            recovery_hint: "Verify the key name is valid".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    if managed_sway { Err(e) } else { Ok(()) }
                } else {
                    Err(e)
                }
            }
        }
    }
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
    }
    Err(error)
}

/// How long `wtype` waits, after creating its virtual keyboard, before it
/// sends the first key.
///
/// The race this closes is between `wtype` and the *focused client*, not
/// between `wtype` and the compositor. A managed headless sway session has no
/// physical keyboard, so its seat advertises the keyboard capability only
/// while some virtual keyboard exists. Every `wtype` run creates one
/// (`zwp_virtual_keyboard_manager_v1.create_virtual_keyboard`), uploads a
/// keymap, waits for one compositor roundtrip, and sends its first key; on
/// exit it destroys the keyboard (wtype 0.4 `main.c`: `main`, `upload_keymap`,
/// `type_keycode`, `run_key`). Sway recomputes the seat capabilities on each
/// device change, so the focused client sees `wl_seat.capabilities(keyboard)`,
/// must dispatch that event and only then binds a `wl_keyboard`; after the run
/// it sees the capability withdrawn and releases it again. `wtype`'s
/// roundtrip waits for the compositor only, so its first key press can reach
/// sway before the client's `wl_seat.get_keyboard` does. The press then has
/// no `wl_keyboard` to go to, the client's new keyboard is entered with the
/// key already listed as held, and the client sees only the release: the
/// keystroke is lost.
///
/// Evidence, from `WAYLAND_DEBUG=1` on the GTK 4 fixture
/// (`fixtures/computer-use/gtk/fixture.py`) in a headless managed sway 1.11
/// session with `wtype -k F12` and no delay: the client dispatched
/// `capabilities(2)` 1.4 to 2.7 ms after `wtype` sent its keymap, and in five
/// of six runs its `wl_keyboard.enter` carried the key in its pressed-keys
/// array followed by a lone release. Key trials through sway IPC (a key sent,
/// then the focused window checked): Escape into a secondary window landed
/// 3 of 10 with no delay even when the window had held focus for 2 s, so the
/// loss is not a focus race; with 20, 50, 100 and 200 ms delays it landed
/// 15 of 15 each, and with no delay but a long-lived virtual keyboard holding
/// the seat's keyboard capability for the whole run, 45 of 45 across
/// `ctrl+p`, Escape and Return. Without this delay the capture pass end-to-end
/// test (`test_a_capture_pass_records_screens_with_their_navigation`) fails
/// three runs in three, a reset Escape being dropped.
///
/// The client's dispatch latency is not observable from here, so this is a
/// bound rather than a readiness signal: 200 ms is two orders of magnitude
/// above the measured window, and costs one pause per `ah desktop key`/`type`
/// call. `wtype -s` sleeps where it appears in the argument list, which is
/// after the keyboard and its keymap exist, so the delay goes first.
///
/// The race could instead be removed by keeping one virtual keyboard alive for
/// the whole managed session (the 45-of-45 row above), so the client binds a
/// keyboard once. That needs a long-lived helper process inside every managed
/// session -- `wtype -s` cannot hold a keyboard for more than about 71 minutes
/// (it sleeps with `usleep(ms * 1000)` in 32 bits) -- and a runtime dependency
/// of the compositor itself on that helper, which a bounded per-call pause
/// does not need.
#[cfg(target_os = "linux")]
const WTYPE_KEYBOARD_BIND_SETTLE_MS: u32 = 200;

/// The leading `wtype` arguments that give the focused client time to bind a
/// keyboard before any key arrives (see [`WTYPE_KEYBOARD_BIND_SETTLE_MS`]).
#[cfg(target_os = "linux")]
fn wtype_keyboard_bind_settle_args() -> [String; 2] {
    ["-s".to_string(), WTYPE_KEYBOARD_BIND_SETTLE_MS.to_string()]
}

#[cfg(target_os = "linux")]
fn wtype_text(target: &super::session::DesktopTargetSession, text: &str) -> Result<()> {
    let mut cmd = std::process::Command::new("wtype");
    apply_wayland_input_environment(target, &mut cmd)?;
    cmd.args(wtype_keyboard_bind_settle_args());
    cmd.arg("--").arg(text);
    run_input_command(cmd, "wtype text")
}

#[cfg(target_os = "linux")]
fn wtype_key(target: &super::session::DesktopTargetSession, key: &str) -> Result<()> {
    let mut cmd = std::process::Command::new("wtype");
    apply_wayland_input_environment(target, &mut cmd)?;
    cmd.args(wtype_keyboard_bind_settle_args());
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
    // One classification rule for the whole desktop module — see
    // [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
    // `wtype` speaks the Wayland virtual-keyboard protocol and has no X11 path,
    // so anything that is not a Wayland socket is refused by name rather than
    // pointed at `WAYLAND_DISPLAY` and left to fail obscurely.
    let socket = match super::session::SessionDisplay::from_session_handle(display_handle) {
        Some(super::session::SessionDisplay::Wayland(socket)) => socket,
        Some(super::session::SessionDisplay::X11(display)) => anyhow::bail!(
            "wtype fallback requires a Wayland display, but session {} is on {display}",
            target.entity.id
        ),
        None => anyhow::bail!("desktop session {} has no display handle", target.entity.id),
    };

    cmd.env("WAYLAND_DISPLAY", socket)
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
fn run_input_command(cmd: std::process::Command, label: &str) -> Result<()> {
    let output = super::linux_pointer::command_output_with_timeout(cmd, &format!("run {label}"))?;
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_path_to_xpath_empty() {
        assert_xpath_cases("test_path_to_xpath_empty", &[("/", "//*"), ("", "//*")]);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // ---- parse_key_name ----

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_parse_key_name_unknown() {
        assert_eq!(parse_key_name("x"), None);
        assert_eq!(parse_key_name("unknown"), None);
    }

    // ---- parse_key_combo ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_key_combo_single() {
        let keys = parse_key_combo("Return");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0], (w3c_keys::RETURN, false));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_key_combo_ctrl_s() {
        let keys = parse_key_combo("ctrl+s");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], (w3c_keys::CONTROL, true));
        assert_eq!(keys[1], ('s', false));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_key_combo_ctrl_shift_a() {
        let keys = parse_key_combo("ctrl+shift+a");
        assert_eq!(keys.len(), 3);
        assert_eq!(keys[0], (w3c_keys::CONTROL, true));
        assert_eq!(keys[1], (w3c_keys::SHIFT, true));
        assert_eq!(keys[2], ('a', false));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_key_combo_alt_f4() {
        let keys = parse_key_combo("alt+F4");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], (w3c_keys::ALT, true));
        assert_eq!(keys[1], (w3c_keys::F4, false));
    }

    // ---- build_key_actions_payload ----

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_build_key_actions_payload_single_key() {
        let payload = build_key_actions_payload("Tab");
        let key_actions = payload["actions"][0]["actions"].as_array().unwrap();
        // Tab down, Tab up = 2 actions
        assert_eq!(key_actions.len(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_wtype_args_for_key_combo_ctrl_s() {
        assert_eq!(
            wtype_args_for_key_combo("ctrl+s").unwrap(),
            vec!["-M", "ctrl", "-k", "s", "-m", "ctrl"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_wtype_args_for_key_combo_ctrl_shift_tab() {
        assert_eq!(
            wtype_args_for_key_combo("ctrl+shift+Tab").unwrap(),
            vec![
                "-M", "ctrl", "-M", "shift", "-k", "Tab", "-m", "shift", "-m", "ctrl"
            ]
        );
    }

    /// Regression test for keystrokes lost when `wtype`'s first key reaches
    /// sway before the focused client has bound a keyboard for the virtual
    /// keyboard that run created (see [`WTYPE_KEYBOARD_BIND_SETTLE_MS`]). The delay
    /// must come first, because `wtype` executes its arguments in order. The
    /// behaviour itself is asserted end to end by
    /// `test_a_capture_pass_records_screens_with_their_navigation`, which
    /// fails when the delay is removed.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_wtype_waits_for_the_client_keyboard_before_the_first_key() {
        let settle = wtype_keyboard_bind_settle_args();
        assert_eq!(settle[0], "-s");
        let millis: u32 = settle[1].parse().expect("settle delay is a number of milliseconds");
        assert!(
            millis >= 150,
            "the delay must stay well above the measured keyboard-bind window: {millis}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_wtype_args_for_key_combo_rejects_non_modifier_prefix() {
        let error = wtype_args_for_key_combo("x+y").unwrap_err().to_string();
        assert!(
            error.contains("unsupported wtype modifier"),
            "unexpected error: {error}"
        );
    }
}
