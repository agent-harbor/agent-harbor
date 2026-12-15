// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS current-user read/write tools, driven through a real Appium Mac2
//! session (Computer-Use M3.a).
//!
//! # Why this exists next to [`super::macos_substrate`]
//!
//! [`super::macos_substrate`] talks to `AXUIElement` in-process. That is the
//! right substrate for the things that have no WebDriver equivalent — pointer
//! and keyboard synthesis through `CGEvent`, window enumeration for the GUI
//! launchers — and it stays responsible for those. It is *not* the substrate
//! the milestone asks for on the read/write path: M3.a pins Appium Mac2 (M3.a
//! deliverable 1) precisely so macOS reads go over the same WebDriver contract
//! Linux uses, and so an Appium crash is a recoverable, observable event
//! instead of an invisible in-process failure.
//!
//! # Reusing the Linux JSON contracts unchanged (M3.a deliverable 3)
//!
//! Nothing here defines a macOS-shaped node. The output type is
//! [`AccessibilityNode`] from `ah-domain-types`, byte-for-byte the same
//! contract the Linux reader emits, and the *vocabulary* poured into it is the
//! AT-SPI spelling the CLI already documents: `application`, `frame`,
//! `push button`, `text`, `password text`, `label`, and the
//! `enabled`/`disabled`/`focusable`/`focused` state names. [`normalize_role`]
//! is the only translation layer, and it agrees with
//! [`super::macos_substrate::normalize_role`] role for role, so the two macOS
//! readers cannot drift apart.
//!
//! # The two shapes Mac2 gives us, measured
//!
//! `GET /session/{id}/source` returns XML whose element names are XCUI type
//! names and whose attributes carry the state:
//!
//! ```xml
//! <XCUIElementTypeApplication title="Agent Harbor Test Fixture" ...>
//!   <XCUIElementTypeWindow title="Agent Harbor Test Fixture" x="624" ...>
//!     <XCUIElementTypeStaticText value="Username" label="Username Label" .../>
//!     <XCUIElementTypeTextField value="" label="Username" enabled="true" .../>
//!     <XCUIElementTypeSecureTextField label="Password" enabled="true" .../>
//!     <XCUIElementTypeButton title="Login" enabled="true" .../>
//!     <XCUIElementTypeButton title="Disabled Action" enabled="false" .../>
//!     <XCUIElementTypeStaticText value="Status: Ready" .../>
//!   </XCUIElementTypeWindow>
//!   <XCUIElementTypeMenuBar .../>
//! </XCUIElementTypeApplication>
//! ```
//!
//! Two properties of that document decided the design:
//!
//! * **The secure field is its own element type.** Through the raw
//!   `AXUIElement` API a password field reports role `AXTextField` and is only
//!   distinguishable by its `AXSecureTextField` *subrole*; Mac2 has already
//!   resolved that into `XCUIElementTypeSecureTextField`, so the golden
//!   contract's `password text` role falls out of a plain type mapping with no
//!   subrole probing.
//! * **`focused` is not in the source.** The XML carries `enabled` and
//!   `selected` but no focus flag, even though every element answers
//!   `GET /element/{id}/attribute/focused`. Probing every node would cost one
//!   HTTP round trip per element, so [`Mac2Client::read_tree`] instead asks for
//!   the *active* element once and marks the single node that matches it. See
//!   `Mac2Client::mark_focused` for why the match is on role + bounds.
//!
//! # Element paths
//!
//! Paths use the scheme [`super::macos_substrate::build_node`] already
//! established on macOS — `/{app}/{role}[{child_index}]`, where the index is
//! the absolute position among the parent's children — so a path read from one
//! macOS reader means the same thing to the other.
//!
//! That scheme converts to a Mac2 XPath with no ambiguity, which is what makes
//! a path usable for writes. Measured against the fixture: Mac2 evaluates XPath
//! with the *application* element as the query root, so `/` addresses the
//! application's children. `/*[1]` resolves to the window and `/*[1]/*[4]` to
//! the secure text field, while `/XCUIElementTypeApplication/...` matches
//! nothing at all. [`path_to_xcui_xpath`] therefore drops the leading
//! application segment and emits one `*[n]` step per remaining segment. The
//! role token in each segment is not thrown away: [`Mac2Client::element_at_path`]
//! re-reads the resolved element's type and rejects a mismatch, so a path that
//! has gone stale because the tree changed shape fails loudly instead of acting
//! on whatever now occupies that index.

use std::collections::BTreeSet;
use std::time::Duration;

use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::{Context, Result, anyhow, bail};

/// How long a single WebDriver request may take.
///
/// Creating a Mac2 session is the slow one: it builds and launches the
/// WebDriverAgentMac XCTest bundle through `xcodebuild`, which takes ~90s from
/// cold DerivedData and ~7s warm. Everything else answers in milliseconds.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------
// Role and state vocabulary
// ---------------------------------------------------------------------------

/// Map an `XCUIElementType*` name onto the AT-SPI role vocabulary the CLI
/// speaks on every platform.
///
/// Kept in lockstep with [`super::macos_substrate::normalize_role`]: the two
/// macOS readers must not disagree about what a button is called. The fallback
/// strips the `XCUIElementType` prefix and lowercases, which is the same shape
/// of fallback the `AXUIElement` reader applies to `AX`-prefixed roles.
pub fn normalize_role(xcui_type: &str) -> String {
    let bare = xcui_type.strip_prefix("XCUIElementType").unwrap_or(xcui_type);
    match bare {
        "Application" => "application",
        "Window" => "frame",
        "Sheet" => "dialog",
        "Dialog" => "dialog",
        "Drawer" | "Group" | "Other" | "LayoutArea" | "LayoutItem" => "panel",
        "Button" | "ToolbarButton" => "push button",
        "CheckBox" => "check box",
        "RadioButton" => "radio button",
        "PopUpButton" | "ComboBox" | "MenuButton" => "combo box",
        "TextField" | "TextView" | "SearchField" => "text",
        "SecureTextField" => "password text",
        "StaticText" => "label",
        "ScrollArea" => "scroll pane",
        "ScrollBar" => "scroll bar",
        "Table" => "table",
        "TableRow" => "table row",
        "TableColumn" => "table column",
        "Cell" => "table cell",
        "Outline" => "tree",
        "OutlineRow" => "tree item",
        "List" => "list",
        "TabGroup" => "page tab list",
        "Tab" => "page tab",
        "Toolbar" => "tool bar",
        "MenuBar" => "menu bar",
        "MenuBarItem" => "menu item",
        "Menu" => "menu",
        "MenuItem" => "menu item",
        "Image" => "image",
        "Link" => "link",
        "Slider" => "slider",
        "ProgressIndicator" => "progress bar",
        "SplitGroup" => "split pane",
        "WebView" => "document web",
        "StatusBar" => "status bar",
        "Switch" | "Toggle" => "toggle button",
        "Stepper" => "spin button",
        other => return other.to_lowercase(),
    }
    .to_string()
}

/// Whether an element of this type can take keyboard focus.
///
/// Mac2's source XML has no `focusable` attribute — unlike AT-SPI, which
/// publishes one — so the canonical `focusable` state has to come from the
/// control's kind. This list is the set of AppKit controls that accept first
/// responder status, which is what `focusable` means in the contract.
fn is_focusable_role(xcui_type: &str) -> bool {
    let bare = xcui_type.strip_prefix("XCUIElementType").unwrap_or(xcui_type);
    matches!(
        bare,
        "TextField"
            | "SecureTextField"
            | "TextView"
            | "SearchField"
            | "Button"
            | "ToolbarButton"
            | "CheckBox"
            | "RadioButton"
            | "PopUpButton"
            | "ComboBox"
            | "MenuButton"
            | "Slider"
            | "Stepper"
            | "Switch"
            | "Toggle"
            | "Link"
            | "Tab"
            | "DatePicker"
            | "ColorWell"
    )
}

/// Whether text can be written into an element of this type.
fn accepts_text(xcui_type: &str) -> bool {
    let bare = xcui_type.strip_prefix("XCUIElementType").unwrap_or(xcui_type);
    matches!(
        bare,
        "TextField" | "SecureTextField" | "TextView" | "SearchField" | "ComboBox"
    )
}

/// The accessibility actions this module can actually perform on an element.
///
/// Deliberately derived from what the write tools implement rather than copied
/// out of the source document, because Mac2's source carries no action list at
/// all. Advertising `click` on an element that the macOS writer cannot click
/// would be a contract lie; every name emitted here is dispatched by
/// [`Mac2Client::perform_action`].
fn actions_for(xcui_type: &str) -> Vec<String> {
    let mut actions = vec!["click".to_string()];
    if is_focusable_role(xcui_type) {
        actions.push("focus".to_string());
    }
    if accepts_text(xcui_type) {
        actions.push("set_value".to_string());
    }
    actions
}

// ---------------------------------------------------------------------------
// Source parsing
// ---------------------------------------------------------------------------

/// One parsed XCUI element, before it is turned into a contract node.
#[derive(Debug, Clone)]
struct XcuiElement {
    xcui_type: String,
    attrs: Vec<(String, String)>,
    children: Vec<XcuiElement>,
}

impl XcuiElement {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn non_empty_attr(&self, key: &str) -> Option<&str> {
        self.attr(key).filter(|value| !value.is_empty())
    }
}

/// Parse the XML returned by `GET /session/{id}/source` into the canonical
/// contract tree.
///
/// `max_depth` counts levels below the root, matching `--max-depth` on the CLI
/// and the Linux reader's interpretation of the same flag.
pub fn parse_mac2_source(xml: &str, max_depth: u32) -> Result<AccessibilityNode> {
    let element = parse_source_element(xml)?;
    Ok(build_node(&element, root_path(&element), max_depth))
}

/// The root path for an application element: `/` plus its title, with spaces
/// underscored — the same spelling [`super::macos_substrate::desktop_tree`]
/// produces, so a path is portable between the two macOS readers.
fn root_path(root: &XcuiElement) -> String {
    let name = root
        .non_empty_attr("title")
        .or_else(|| root.non_empty_attr("label"))
        .map(|title| title.replace(' ', "_"))
        .unwrap_or_else(|| normalize_role(&root.xcui_type).replace(' ', "_"));
    format!("/{name}")
}

fn build_node(element: &XcuiElement, path: String, depth_remaining: u32) -> AccessibilityNode {
    let role = normalize_role(&element.xcui_type);

    // `title` first, then `label`: the same precedence the AXUIElement reader
    // applies to AXTitle/AXDescription. The fixture relies on it — its buttons
    // carry a title, its fields carry only an accessibility label.
    let name = element
        .non_empty_attr("title")
        .or_else(|| element.non_empty_attr("label"))
        .unwrap_or_default()
        .to_string();

    let value = element.non_empty_attr("value").map(str::to_string);

    let bounds = element_bounds(element);

    let children = if depth_remaining == 0 {
        Vec::new()
    } else {
        element
            .children
            .iter()
            .enumerate()
            .map(|(index, child)| {
                let child_role = normalize_role(&child.xcui_type).replace(' ', "_");
                build_node(
                    child,
                    format!("{path}/{child_role}[{index}]"),
                    depth_remaining - 1,
                )
            })
            .collect()
    };

    AccessibilityNode {
        path,
        role,
        name,
        states: collect_states(element),
        // `text` mirrors `value` exactly as the AXUIElement reader does, so a
        // static text node reports its rendered string in both fields.
        text: value.clone(),
        value,
        bounds,
        actions: actions_for(&element.xcui_type),
        children,
    }
}

fn element_bounds(element: &XcuiElement) -> Option<[f64; 4]> {
    let number = |key: &str| element.attr(key).and_then(|raw| raw.parse::<f64>().ok());
    Some([
        number("x")?,
        number("y")?,
        number("width")?,
        number("height")?,
    ])
}

/// Translate the source document's boolean attributes into contract states.
///
/// `enabled` is rendered as the presence of `enabled` *or* `disabled` rather
/// than as an omission, because the golden contract asserts `disabled` on the
/// fixture's inert button and a missing state cannot express that.
fn collect_states(element: &XcuiElement) -> Vec<String> {
    let mut states = Vec::new();
    match element.attr("enabled") {
        Some("true") => states.push("enabled".to_string()),
        Some("false") => states.push("disabled".to_string()),
        _ => {}
    }
    if is_focusable_role(&element.xcui_type) {
        states.push("focusable".to_string());
    }
    if element.attr("selected") == Some("true") {
        states.push("selected".to_string());
    }
    states
}

// ---------------------------------------------------------------------------
// Minimal XML reader for the Mac2 source document
// ---------------------------------------------------------------------------

/// Parse the single root element out of a Mac2 source document.
///
/// The document is machine-generated by WebDriverAgentMac: one root element,
/// attributes in `name="value"` form, no text content, no CDATA, no comments,
/// no namespaces. A hand-written reader covers it exactly and keeps the CLI
/// free of an XML dependency, which is the same trade the Linux reader makes in
/// [`super::tree`]; the attribute lexer is literally shared with it.
fn parse_source_element(xml: &str) -> Result<XcuiElement> {
    let body = skip_prolog(xml.trim());
    let (element, _) =
        parse_element(body).ok_or_else(|| anyhow!("Mac2 page source contains no XML element"))?;
    Ok(element)
}

fn skip_prolog(input: &str) -> &str {
    let mut rest = input;
    loop {
        let trimmed = rest.trim_start();
        if let Some(after) =
            trimmed.strip_prefix("<?").and_then(|s| s.find("?>").map(|i| &s[i + 2..]))
        {
            rest = after;
            continue;
        }
        if trimmed.starts_with("<!") {
            if let Some(end) = trimmed.find('>') {
                rest = &trimmed[end + 1..];
                continue;
            }
        }
        return trimmed;
    }
}

fn parse_element(input: &str) -> Option<(XcuiElement, &str)> {
    let s = input.trim_start();
    if !s.starts_with('<') || s.starts_with("</") {
        return None;
    }
    let tag_end = s.find('>')?;
    let self_closing = s[..tag_end].ends_with('/');
    let tag_body = if self_closing {
        &s[1..tag_end - 1]
    } else {
        &s[1..tag_end]
    };

    let xcui_type = tag_body.split_whitespace().next().unwrap_or_default().to_string();
    let attrs = super::tree::parse_xml_attributes(tag_body);

    let mut rest = &s[tag_end + 1..];
    let mut children = Vec::new();
    if !self_closing {
        while let Some((child, after)) = parse_element(rest) {
            children.push(child);
            rest = after;
        }
        let close = format!("</{xcui_type}>");
        rest = match rest.find(&close) {
            Some(position) => &rest[position + close.len()..],
            // A truncated document is a protocol error, not something to guess
            // at; stop here and let the caller see the partial tree.
            None => "",
        };
    }

    Some((
        XcuiElement {
            xcui_type,
            attrs,
            children,
        },
        rest,
    ))
}

// ---------------------------------------------------------------------------
// Element paths -> Mac2 XPath
// ---------------------------------------------------------------------------

/// Convert a canonical macOS element path into a Mac2 XPath expression.
///
/// Returns the XPath and the role token the final segment claims, so the caller
/// can verify the resolved element is still the one the path named.
///
/// The leading application segment is dropped: Mac2 evaluates XPath with the
/// application element as the query root, so `/*[1]` is its first child.
pub fn path_to_xcui_xpath(path: &str) -> Result<(String, Option<String>)> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        bail!("element path must not be empty");
    }
    let mut segments = trimmed.split('/');
    // The application segment carries no index; it is the query root itself.
    segments.next();

    let mut xpath = String::new();
    let mut last_role = None;
    for segment in segments {
        let (role, index) = parse_path_segment(segment).ok_or_else(|| {
            anyhow!("malformed element path segment `{segment}` in `{path}`; expected role[index]")
        })?;
        xpath.push_str(&format!("/*[{}]", index + 1));
        last_role = Some(role);
    }
    if xpath.is_empty() {
        bail!(
            "element path `{path}` names the application itself; \
             actions need a path to an element inside it"
        );
    }
    Ok((xpath, last_role))
}

fn parse_path_segment(segment: &str) -> Option<(String, usize)> {
    let (role, rest) = segment.rsplit_once('[')?;
    let index = rest.strip_suffix(']')?.parse().ok()?;
    Some((role.replace('_', " "), index))
}

// ---------------------------------------------------------------------------
// WebDriver client
// ---------------------------------------------------------------------------

/// A Mac2 WebDriver session, scoped to one application, torn down on drop of
/// the surrounding future by an explicit [`Mac2Client::delete_session`] call.
pub struct Mac2Client {
    base_url: String,
    http: reqwest::Client,
}

impl Mac2Client {
    pub fn new(endpoint: &str) -> Self {
        Self {
            base_url: endpoint.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .expect("failed to build HTTP client"),
        }
    }

    /// `GET /status` — is an Appium server answering at all?
    pub async fn check_status(&self) -> Result<()> {
        let response = self
            .http
            .get(format!("{}/status", self.base_url))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| {
                format!(
                    "connecting to Appium at {}",
                    super::appium_server::redacted_endpoint(&self.base_url)
                )
            })?;
        if !response.status().is_success() {
            bail!(
                "Appium at {} returned HTTP {}",
                super::appium_server::redacted_endpoint(&self.base_url),
                response.status()
            );
        }
        Ok(())
    }

    /// `POST /session` — create a Mac2 session bound to `bundle_id`.
    ///
    /// `noReset`/`skipAppKill` keep the driver from restarting or terminating
    /// the target: a current-user session attaches to the application the
    /// operator (or the test) already launched, and killing it would destroy
    /// the very state the caller is about to read.
    pub async fn create_session(&self, bundle_id: Option<&str>) -> Result<String> {
        let body = serde_json::json!({
            "capabilities": {
                "alwaysMatch": super::appium_server::mac2_session_capabilities(bundle_id)
            }
        });

        let response = self
            .http
            .post(format!("{}/session", self.base_url))
            .json(&body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("creating Mac2 session")?;
        let status = response.status();
        let payload: serde_json::Value =
            response.json().await.context("parsing Mac2 create-session response")?;
        if !status.is_success() {
            let message = payload["value"]["message"].as_str().unwrap_or("unknown error");
            bail!("Mac2 create-session failed (HTTP {status}): {message}");
        }
        payload["value"]["sessionId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("no sessionId in Mac2 create-session response: {payload}"))
    }

    pub async fn delete_session(&self, session_id: &str) {
        let _ = self
            .http
            .delete(format!("{}/session/{session_id}", self.base_url))
            .send()
            .await
            .map_err(reqwest::Error::without_url);
    }

    /// `GET /session/{id}/source` — the accessibility tree as XML.
    pub async fn page_source(&self, session_id: &str) -> Result<String> {
        let payload = self
            .get_json(&format!("/session/{session_id}/source"), "Mac2 page source")
            .await?;
        payload["value"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("no string value in Mac2 source response: {payload}"))
    }

    /// Read the application tree and mark the focused element.
    pub async fn read_tree(&self, session_id: &str, max_depth: u32) -> Result<AccessibilityNode> {
        let source = self.page_source(session_id).await?;
        let mut tree = parse_mac2_source(&source, max_depth)?;
        self.mark_focused(session_id, &mut tree).await;
        Ok(tree)
    }

    /// Add the `focused` state to the node holding keyboard focus.
    ///
    /// Mac2's source document omits focus, so it is fetched once through
    /// `GET /element/active` and matched back onto the tree by role and bounds.
    /// Bounds alone are not enough — the fixture's window controls and its
    /// zero-sized menu items share rectangles — and role alone obviously is
    /// not, so the pair is required to be *unique* before anything is marked.
    /// An ambiguous or absent match leaves the tree untouched: reporting no
    /// focus is recoverable, reporting the wrong element is not.
    ///
    /// Failures here are deliberately swallowed. An application with nothing
    /// focused answers `/element/active` with an error, and that is a normal
    /// state of the world, not a failed read.
    async fn mark_focused(&self, session_id: &str, tree: &mut AccessibilityNode) {
        let Ok(Some(element_id)) = self.active_element(session_id).await else {
            return;
        };
        let Ok(xcui_type) = self.element_attribute(session_id, &element_id, "amType").await else {
            return;
        };
        let Ok(rect) = self.element_rect(session_id, &element_id).await else {
            return;
        };
        let role = normalize_role(&xcui_type);

        let mut matches = Vec::new();
        collect_paths_matching(tree, &role, rect, &mut matches);
        if let [path] = matches.as_slice() {
            let path = path.clone();
            if let Some(node) = node_at_path_mut(tree, &path) {
                if !node.states.iter().any(|state| state == "focused") {
                    node.states.push("focused".to_string());
                }
            }
        }
    }

    async fn active_element(&self, session_id: &str) -> Result<Option<String>> {
        let response = self
            .http
            .get(format!(
                "{}/session/{session_id}/element/active",
                self.base_url
            ))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("querying the Mac2 active element")?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let payload: serde_json::Value =
            response.json().await.context("parsing Mac2 active-element response")?;
        Ok(element_id_from(&payload["value"]))
    }

    /// `GET /session/{id}/element/{element}/attribute/{name}`.
    pub async fn element_attribute(
        &self,
        session_id: &str,
        element_id: &str,
        name: &str,
    ) -> Result<String> {
        let payload = self
            .get_json(
                &format!("/session/{session_id}/element/{element_id}/attribute/{name}"),
                &format!("Mac2 element attribute `{name}`"),
            )
            .await?;
        match &payload["value"] {
            serde_json::Value::String(value) => Ok(value.clone()),
            serde_json::Value::Null => Ok(String::new()),
            other => Ok(other.to_string()),
        }
    }

    pub async fn element_rect(&self, session_id: &str, element_id: &str) -> Result<[f64; 4]> {
        let payload = self
            .get_json(
                &format!("/session/{session_id}/element/{element_id}/rect"),
                "Mac2 element rectangle",
            )
            .await?;
        let value = &payload["value"];
        let number = |key: &str| {
            value[key]
                .as_f64()
                .ok_or_else(|| anyhow!("no numeric {key} in Mac2 element-rect response: {payload}"))
        };
        Ok([
            number("x")?,
            number("y")?,
            number("width")?,
            number("height")?,
        ])
    }

    /// `POST /session/{id}/element` — resolve an XPath to an element id.
    pub async fn find_element_by_xpath(&self, session_id: &str, xpath: &str) -> Result<String> {
        let response = self
            .http
            .post(format!("{}/session/{session_id}/element", self.base_url))
            .json(&serde_json::json!({ "using": "xpath", "value": xpath }))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("resolving a Mac2 element by XPath")?;
        let status = response.status();
        let payload: serde_json::Value =
            response.json().await.context("parsing Mac2 find-element response")?;
        if !status.is_success() {
            let message = payload["value"]["message"].as_str().unwrap_or("element not found");
            bail!("Mac2 find-element failed (HTTP {status}) for xpath `{xpath}`: {message}");
        }
        element_id_from(&payload["value"])
            .ok_or_else(|| anyhow!("no element id in Mac2 find-element response: {payload}"))
    }

    /// Resolve a canonical element path, verifying it still names that role.
    pub async fn element_at_path(&self, session_id: &str, path: &str) -> Result<String> {
        let (xpath, expected_role) = path_to_xcui_xpath(path)?;
        let element_id = self.find_element_by_xpath(session_id, &xpath).await?;

        if let Some(expected_role) = expected_role {
            let xcui_type = self.element_attribute(session_id, &element_id, "amType").await?;
            let actual_role = normalize_role(&xcui_type);
            if actual_role != expected_role {
                bail!(
                    "element path `{path}` is stale: it names a `{expected_role}` but that \
                     position now holds a `{actual_role}`. Re-read the tree with \
                     `ah desktop tree` and use an updated path."
                );
            }
        }
        Ok(element_id)
    }

    /// `POST /session/{id}/element/{element}/click`.
    pub async fn click_element(&self, session_id: &str, element_id: &str) -> Result<()> {
        self.post_ok(
            &format!("/session/{session_id}/element/{element_id}/click"),
            &serde_json::json!({}),
            "clicking a Mac2 element",
        )
        .await
    }

    /// `POST /session/{id}/element/{element}/value` — write text into a field.
    pub async fn set_element_value(
        &self,
        session_id: &str,
        element_id: &str,
        text: &str,
    ) -> Result<()> {
        self.post_ok(
            &format!("/session/{session_id}/element/{element_id}/value"),
            // Both spellings are sent because the W3C shape is `text` while
            // several WebDriver clients (and WDA's own handler) still read
            // `value` as an array of graphemes.
            &serde_json::json!({
                "text": text,
                "value": text.chars().map(|c| c.to_string()).collect::<Vec<_>>(),
            }),
            "writing a value into a Mac2 element",
        )
        .await
    }

    /// Dispatch a canonical accessibility action onto an element.
    ///
    /// The vocabulary is the AT-SPI one the CLI documents, so a script written
    /// against the Linux provider keeps working: `click`/`activate`/`press`
    /// press the control, `focus` gives it keyboard focus (AppKit focuses a
    /// control by clicking it, which is also how the Linux provider implements
    /// `focus`), and `set_value` writes text.
    pub async fn perform_action(
        &self,
        session_id: &str,
        element_id: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<()> {
        match action {
            "click" | "activate" | "press" | "focus" => {
                self.click_element(session_id, element_id).await
            }
            "set_value" => {
                let value = value
                    .ok_or_else(|| anyhow!("the `set_value` action requires a value to write"))?;
                self.set_element_value(session_id, element_id, value).await
            }
            other => bail!(
                "unsupported macOS accessibility action `{other}`; \
                 supported actions are click, activate, press, focus, set_value"
            ),
        }
    }

    async fn get_json(&self, path: &str, what: &str) -> Result<serde_json::Value> {
        let response = self
            .http
            .get(format!("{}{path}", self.base_url))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("requesting {what}"))?;
        let status = response.status();
        let payload: serde_json::Value =
            response.json().await.with_context(|| format!("parsing {what} response"))?;
        if !status.is_success() {
            let message = payload["value"]["message"].as_str().unwrap_or("unknown error");
            bail!("{what} failed (HTTP {status}): {message}");
        }
        Ok(payload)
    }

    async fn post_ok(&self, path: &str, body: &serde_json::Value, what: &str) -> Result<()> {
        let response = self
            .http
            .post(format!("{}{path}", self.base_url))
            .json(body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| what.to_string())?;
        let status = response.status();
        if !status.is_success() {
            let payload: serde_json::Value =
                response.json().await.unwrap_or_else(|_| serde_json::json!({}));
            let message = payload["value"]["message"].as_str().unwrap_or("request failed");
            bail!("{what} failed (HTTP {status}): {message}");
        }
        Ok(())
    }
}

/// Pull a WebDriver element id out of a response value, accepting both the W3C
/// `element-6066-…` key and the legacy `ELEMENT` key.
fn element_id_from(value: &serde_json::Value) -> Option<String> {
    let object = value.as_object()?;
    for (key, value) in object {
        if key.starts_with("element-") || key == "ELEMENT" {
            if let Some(id) = value.as_str() {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn collect_paths_matching(
    node: &AccessibilityNode,
    role: &str,
    rect: [f64; 4],
    out: &mut Vec<String>,
) {
    if node.role == role && node.bounds == Some(rect) {
        out.push(node.path.clone());
    }
    for child in &node.children {
        collect_paths_matching(child, role, rect, out);
    }
}

fn node_at_path_mut<'a>(
    node: &'a mut AccessibilityNode,
    path: &str,
) -> Option<&'a mut AccessibilityNode> {
    if node.path == path {
        return Some(node);
    }
    for child in &mut node.children {
        if let Some(found) = node_at_path_mut(child, path) {
            return Some(found);
        }
    }
    None
}

/// Every distinct role present in a tree — used by callers that want to assert
/// the platform produced the contract's required vocabulary.
pub fn roles_in(tree: &AccessibilityNode) -> BTreeSet<String> {
    let mut roles = BTreeSet::new();
    fn walk(node: &AccessibilityNode, roles: &mut BTreeSet<String>) {
        roles.insert(node.role.clone());
        for child in &node.children {
            walk(child, roles);
        }
    }
    walk(tree, &mut roles);
    roles
}

// ---------------------------------------------------------------------------
// Session-scoped Appium server lifecycle
// ---------------------------------------------------------------------------

/// What a desktop session knows about its Appium server; defined beside the
/// launch code so its parsing is tested on every Unix host.
pub use super::appium_server::AppiumServerRecord;

/// Where a session's Appium record lives.
pub fn record_path(session_id: &str) -> std::path::PathBuf {
    super::session::metadata_dir().join(format!("{session_id}.appium.json"))
}

/// The session's record, read only as a regular file of bounded size
/// ([`super::appium_server::read_record_file`]): a FIFO or a link planted under
/// its name is refused rather than read.
pub fn load_record(session_id: &str) -> Option<AppiumServerRecord> {
    let bytes = super::appium_server::read_record_file(&record_path(session_id))?;
    serde_json::from_slice(&bytes).ok()
}

fn save_record(session_id: &str, record: &AppiumServerRecord) -> Result<()> {
    let path = record_path(session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create desktop session metadata dir {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(record).context("serialize Appium server record")?;
    // The record carries the endpoint's secret base path (SEC-498): replace it
    // with a fresh `0600` file, never writing through whatever is in its place.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("remove {}", path.display()));
        }
    }
    super::appium_server::write_new_private_file(&path, &bytes)
        .with_context(|| format!("write Appium server record to {}", path.display()))
}

pub fn forget_record(session_id: &str) {
    let _ = std::fs::remove_file(record_path(session_id));
}

/// The WebDriverAgent ports the servers of sessions other than `session_id`
/// were given. WebDriverAgent binds its port only at a server's first
/// WebDriver session, so a port probe alone would hand two servers the same
/// one.
///
/// An error when this user's processes or the records cannot be read
/// completely: a session would then look stopped, or its record unread, and
/// its port free.
fn wda_ports_of_other_sessions(session_id: &str) -> Result<Vec<u16>> {
    let running = session_server_running_now().ok_or_else(|| {
        anyhow!(
            "cannot list this user's processes completely, so the WebDriverAgent ports other \
             desktop sessions hold are unknown; try again"
        )
    })?;
    let records = read_records().ok_or_else(|| {
        anyhow!(
            "cannot read every desktop session's Appium record, so the WebDriverAgent ports \
             other sessions hold are unknown"
        )
    })?;
    Ok(super::appium_server::wda_ports_held_by_others(
        session_id, records, running,
    ))
}

/// The session's private Appium directory: Appium's `--tmp`, and so in the
/// argv of its server, launcher and watcher. Its path in a process's argv is
/// how a running server of that session is recognised.
///
/// It lies under `std::env::temp_dir()` (the session's artifacts dir), so
/// every `ah` process that starts, stops or sweeps sessions must share the
/// `TMPDIR` of the one that started them. The records do too: the metadata
/// dir is under the same `TMPDIR` unless `AH_DESKTOP_SESSION_METADATA_DIR`
/// moves it, so a process with another `TMPDIR` normally sees none of these
/// records at all. Setting that variable without the same `TMPDIR` is not
/// supported: such a process would judge every session's server stopped.
fn session_appium_dir(session_id: &str) -> String {
    super::session::desktop_session_artifacts_dir(session_id)
        .join("appium")
        .display()
        .to_string()
}

/// Whether a session's server runs, judged from one snapshot of this user's
/// processes by the session's Appium directory, never by a record's pid
/// (SEC-764). `None` when the snapshot is not known to be complete: then
/// nothing may be judged stopped.
fn session_server_running_now() -> Option<impl Fn(&str) -> bool> {
    let processes = super::appium_server::processes_of_this_user()?;
    Some(move |session_id: &str| {
        super::appium_server::session_server_running(&processes, &session_appium_dir(session_id))
    })
}

/// Every server record of the metadata directory, as (file name, contents):
/// regular files only; `None` when they cannot all be read
/// ([`super::appium_server::read_record_dir`]).
fn read_records() -> Option<Vec<(String, Vec<u8>)>> {
    super::appium_server::read_record_dir(&super::session::metadata_dir())
}

/// Stop the WebDriverAgent left by every server that is gone without its
/// cleanup — one its host-death watcher stopped, or one that crashed — unless
/// another running session's server holds that port now, and remove its
/// record (SEC-764). Run by every start and stop of a session's server, under
/// the port lock; bounded per sweep
/// ([`super::appium_server::GONE_RECORDS_PER_SWEEP`]).
///
/// Skipped when this user's processes cannot be listed completely, and
/// stopped after [`SWEEP_BUDGET`], so a sweep stays inside the port lock's
/// timeout.
fn stop_orphaned_wda() {
    // Best effort: without the lock the checks are still made, unserialised.
    let _lock = lock_wda_ports();
    let Some(running) = session_server_running_now() else {
        tracing::warn!(
            "cannot list this user's processes completely; leaving gone desktop sessions' \
             WebDriverAgents for a later sweep"
        );
        return;
    };
    let Some(records) = read_records() else {
        tracing::warn!("cannot read every Appium record; leaving the sweep for later");
        return;
    };
    let deadline = std::time::Instant::now() + SWEEP_BUDGET;
    for (session_id, port) in super::appium_server::gone_server_records(records.clone(), &running) {
        if std::time::Instant::now() >= deadline {
            break;
        }
        if let Some(port) = port {
            let held_by_others = super::appium_server::wda_ports_held_by_others(
                &session_id,
                records.clone(),
                &running,
            );
            super::appium_server::stop_wda_listeners(port, &held_by_others);
        }
        forget_record(&session_id);
    }
}

/// How long one sweep of gone servers may take, well inside the port lock's
/// 30 s timeout.
const SWEEP_BUDGET: Duration = Duration::from_secs(20);

/// Is a process still alive?
///
/// `kill(pid, 0)` is the cheapest answer and an honest one *here* only because
/// [`start_server`] reparents the server to launchd: a zombie also answers
/// signal 0, so this check would be useless for a child nobody waits on. See
/// the note on [`start_server`].
fn process_is_alive(pid: u32) -> bool {
    // A pid read from a record may be anything: never let it become 0 or a
    // negative (group) pid.
    let Some(pid) = ah_domain_types::owned_process::plain_pid(pid) else {
        return false;
    };
    // SAFETY: signal 0 performs the permission and existence check without
    // delivering anything; `pid` is a positive pid other than init's.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Stop session `session_id`'s Appium server; answers a pid it sent SIGTERM
/// to. Blocks for up to 10 s in all, however many candidates there are.
///
/// The candidates are every process of this user whose command line is this
/// session's Appium server, from a snapshot of this user's processes, and
/// `record`'s pid when the snapshot does not name it
/// ([`super::appium_server::server_candidates`]): the snapshot is always
/// searched, because a forged record may name an admitted decoy. Every signal
/// goes only to a pid [`super::appium_server::our_running_server_pid`] admits
/// at that moment: a start time present and matching, the process this
/// user's and running Appium `server` with the session's own directory as
/// `--tmp` (SEC-764). A record without a start time (an older build's) is
/// never admitted for its pid.
fn stop_server_process(session_id: &str, record: Option<&AppiumServerRecord>) -> Option<u32> {
    use super::appium_server::{our_running_server_pid, server_candidates, stop_admitted_servers};
    let dir = session_appium_dir(session_id);
    let snapshot = super::appium_server::processes_of_this_user();
    if snapshot.is_none() {
        tracing::warn!(
            session_id,
            "cannot list this user's processes completely; only the recorded Appium pid is \
             considered"
        );
    }
    let candidates = server_candidates(
        record,
        snapshot.as_deref(),
        &dir,
        ah_domain_types::owned_process::process_start_time,
    );
    let admitted = |(pid, start): (u32, Option<u64>)| {
        let candidate = AppiumServerRecord {
            pid,
            endpoint: String::new(),
            restart_count: 0,
            wda_port: None,
            pid_start_time: start,
        };
        our_running_server_pid(&candidate, &dir).ok()
    };
    stop_admitted_servers(
        &candidates,
        admitted,
        // SAFETY: `pid` was just admitted: a positive pid other than init's,
        // of this user's Appium server for this session.
        |pid, signal| unsafe {
            libc::kill(pid, signal);
        },
        || std::thread::sleep(Duration::from_millis(100)),
        100,
    )
    .first()
    .map(|(pid, _)| *pid)
}

/// Start an Appium server for `session_id` on `endpoint`, bounded by the life
/// of process `host_pid` (the session's lifecycle host).
///
/// `endpoint` is either a bare origin (`http://127.0.0.1:<port>`, a new
/// server: it is given a fresh secret base path) or the endpoint the session
/// already records (a restart: its base path is kept, so clients that resolved
/// the session keep working). The returned record's `endpoint` is the one to
/// record and use, base path included (SEC-498; see [`super::appium_server`]).
///
/// The server is *fully detached*, via the classic double fork: `ah` spawns a
/// `/bin/sh` that backgrounds Appium and exits immediately, so the server is
/// reparented to launchd and reaped there.
///
/// Both halves of that matter, and the second one was learned the hard way.
///
/// *Detached*, because a desktop session outlives the `ah` invocation that
/// created it and `ah desktop session restart-appium` runs in a different
/// process again — so the server has to be addressable by pid from anywhere,
/// not held as a `Child` handle by one lucky process.
///
/// *Reparented*, because a plain `Command::spawn` leaves the server a child of
/// the lifecycle host, and that host never calls `waitpid` on it. Kill such a
/// server and it becomes a **zombie**: `kill(pid, 0)` keeps succeeding, so
/// every liveness check in this module — and every caller waiting for the old
/// process to go away before binding its port — would wait forever on a
/// process that is already dead. Reparenting to launchd makes the pid honest.
///
/// Detached is not unbounded: the launcher leaves a watcher beside the server
/// that stops it when `host_pid` is gone, so a host that dies without its
/// teardown (SIGKILL, a crash) does not leave the operator's login session
/// drivable ([`super::appium_server::spawn_guarded`]).
///
/// Each start also gives the server a fresh random WebDriverAgentMac port
/// ([`super::appium_server::allocate_wda_port`], SEC-764). WebDriverAgent's
/// lifetime is the server's, not a WebDriver session's: the Mac2 driver starts
/// it (`xcodebuild test-without-building`) at the first session and keeps it
/// across `DELETE /session` for the next one (appium-mac2-driver 4.3.5,
/// `deleteSession` only deletes WebDriverAgent's own session), and kills it
/// when Appium exits — on SIGTERM Appium deletes its sessions and exits, and
/// the driver's exit handler SIGKILLs the `xcodebuild` processes. Picking a
/// port per server rather than per WebDriver session is therefore what keeps
/// WebDriverAgent from being rebuilt on every command.
pub async fn start_server(
    session_id: &str,
    endpoint: &str,
    restart_count: u32,
    log_path: &std::path::Path,
    host_pid: u32,
) -> Result<AppiumServerRecord> {
    use super::appium_server;

    let address = appium_server::parse_endpoint(endpoint)?;
    if address.host != "127.0.0.1" && address.host != "localhost" && address.host != "::1" {
        bail!(
            "refusing to start an Appium server for desktop session {session_id} on {}: \
             it drives the operator's login session and must listen on loopback only",
            address.host
        );
    }
    let base_path = address.base_path.clone().unwrap_or_else(appium_server::new_base_path);
    let endpoint = appium_server::endpoint_with_base_path(&address, &base_path);
    let shown = appium_server::redacted_endpoint(&endpoint);

    // Anything already listening on the port — with or without our path — is
    // not ours to talk to: the probe is on the bare origin's TCP port.
    if std::net::TcpStream::connect((address.host.as_str(), address.port)).is_ok() {
        bail!(
            "something is already listening on {}:{}; stop it before starting the Appium \
             server for desktop session {session_id}",
            address.host,
            address.port
        );
    }

    let appium = which::which("appium").context(
        "`appium` is required for macOS desktop automation but is not on PATH. \
         It is pinned by the Nix flake (nix/package-sets/computer-use.nix); \
         run inside the dev shell or install the packaged runtime.",
    )?;

    // The log carries the base path: it lives in the session's artifacts dir,
    // which must be the operator's alone.
    let private_dir = log_path
        .parent()
        .ok_or_else(|| anyhow!("Appium log path {} has no parent", log_path.display()))?;
    appium_server::ensure_private_dir(private_dir)?;

    // From choosing the WebDriverAgent port until the record naming it is
    // saved, no other `ah` process may choose one: the lock covers the choice,
    // and the record — saved now, before the up-to-90 s wait for `/status`, and
    // removed if the server never becomes ready — is what the next chooser
    // reads (SEC-764).
    stop_orphaned_wda();
    let port_lock = lock_wda_ports()?;
    let wda_port = appium_server::allocate_wda_port(&wda_ports_of_other_sessions(session_id)?)?;
    // The config, base path included, goes to Appium through a pipe, never a
    // file (SEC-764); one an older build left behind is removed.
    let _ = std::fs::remove_file(private_dir.join("appium-server.json"));
    let config = appium_server::server_config(&address, &base_path, Some(wda_port));
    let pid = appium_server::spawn_guarded(&appium, &config, private_dir, log_path, host_pid)?;

    if private_dir.display().to_string() != session_appium_dir(session_id) {
        tracing::warn!(
            session_id,
            dir = %private_dir.display(),
            "the Appium directory is not at the session's usual path; its server will not be \
             recognised as running"
        );
    }
    let record = AppiumServerRecord {
        pid,
        endpoint: endpoint.clone(),
        restart_count,
        wda_port: Some(wda_port),
        pid_start_time: ah_domain_types::owned_process::process_start_time(pid),
    };
    // No WebDriver session has run yet, so no WebDriverAgent exists: the
    // failure paths below stop Appium only.
    if let Err(error) = save_record(session_id, &record) {
        // Never hold the lock across an await.
        drop(port_lock);
        stop_pid(session_id, &record, false).await;
        return Err(error);
    }
    drop(port_lock);

    let client = Mac2Client::new(&endpoint);
    if let Err(error) = wait_for_server(&client, pid, Duration::from_secs(90)).await {
        stop_pid(session_id, &record, false).await;
        // Only our own record: a replacement may have saved its own since.
        let lock = lock_wda_ports();
        if lock.is_ok() && appium_server::record_names_pid(load_record(session_id).as_ref(), pid) {
            forget_record(session_id);
        }
        drop(lock);
        return Err(error).with_context(|| {
            format!(
                "Appium server for desktop session {session_id} at {shown} did not become ready; \
                 log: {}",
                log_path.display()
            )
        });
    }

    Ok(record)
}

/// Poll `/status` until the server answers, failing early if it exits first.
async fn wait_for_server(client: &Mac2Client, pid: u32, timeout: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if client.check_status().await.is_ok() {
            return Ok(());
        }
        if !process_is_alive(pid) {
            bail!("the Appium server process exited before it became ready");
        }
        if std::time::Instant::now() >= deadline {
            bail!("timed out after {timeout:?} waiting for the Appium server to answer /status");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Stop a server process, escalating to SIGKILL if it does not go quietly.
///
/// SIGTERM first because Appium uses it to shut the WebDriverAgentMac XCTest
/// runner down. Killing Appium outright (or Appium crashing) strands that
/// runner on its port, still listening without authentication, so afterwards,
/// when `with_wda`, the WebDriverAgent still listening on the record's port is
/// stopped too ([`stop_wda_of`]); not when no WebDriverAgent can exist yet.
/// Signals only as [`stop_server_process`] admits.
async fn stop_pid(session_id: &str, record: &AppiumServerRecord, with_wda: bool) {
    let (session, owned) = (session_id.to_string(), record.clone());
    let _ = tokio::task::spawn_blocking(move || stop_server_process(&session, Some(&owned))).await;
    if let (true, Some(port)) = (with_wda, record.wda_port) {
        stop_wda_of(session_id, port);
    }
}

/// Take the lock that serialises choosing WebDriverAgent ports and reading
/// them back (SEC-764), in the metadata directory, which is made this user's
/// alone first. Bounded: a lock held for 30 s is an error, not a hang.
fn lock_wda_ports() -> Result<std::fs::File> {
    let metadata_dir = super::session::metadata_dir();
    if let Some(parent) = metadata_dir.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create the parent of {}", metadata_dir.display()))?;
    }
    ah_domain_types::private_dir::ensure_private_dir_tightened(&metadata_dir)
        .with_context(|| format!("desktop session metadata dir {}", metadata_dir.display()))?;
    super::appium_server::lock_exclusive(
        &metadata_dir.join("wda-ports.lock"),
        Duration::from_secs(30),
    )
}

/// Stop the WebDriverAgent session `session_id`'s server left on `port`,
/// unless another live session's server was given that port in the meantime
/// (re-checked under the port lock), whose WebDriverAgent it then is.
///
/// Skipped when this user's processes cannot be listed completely: which
/// sessions still hold the port is then unknown.
fn stop_wda_of(session_id: &str, port: u16) {
    // Best effort: without the lock the check is still made, unserialised.
    let _lock = lock_wda_ports();
    match wda_ports_of_other_sessions(session_id) {
        Ok(held_by_others) => super::appium_server::stop_wda_listeners(port, &held_by_others),
        Err(error) => tracing::warn!(session_id, port, "{error:#}; WebDriverAgent left running"),
    }
}

/// Stop the recorded Appium server, returning the pid it signalled.
///
/// Synchronous because it runs on teardown paths that are not async, including
/// the lifecycle host's exit. It waits up to 10 s for Appium to exit, kills it
/// if it does not, and then stops whatever of this user's still listens on
/// the server's WebDriverAgent port, as [`stop_pid`] does (SEC-764). It does
/// not wait for Appium's own port to close; [`restart_server`] does.
///
/// Every stop also stops the WebDriverAgent other gone servers left behind
/// ([`stop_orphaned_wda`]), whether or not this session had a record.
///
/// How long it can block, which bounds a teardown and each session of
/// `ah desktop stop-all` (the daemon's revocation does not wait for it): up
/// to 10 s for the server, then for its WebDriverAgent up to 30 s waiting for
/// the port lock plus 3 s, then for the sweep up to 30 s for the lock plus
/// [`SWEEP_BUDGET`] (each gone server's cleanup can overrun it by one
/// WebDriverAgent stop). Every `ps` and `lsof` gives up after 5 s. Roughly
/// 1.5 minutes in the worst case, typically well under a second.
pub fn stop_server(session_id: &str) -> Option<u32> {
    let stopped = stop_recorded_server(session_id);
    stop_orphaned_wda();
    stopped
}

fn stop_recorded_server(session_id: &str) -> Option<u32> {
    // The record is a file, not proof of which process is ours (SEC-764); a
    // refused or unreadable one still has the session's server looked for.
    let record = load_record(session_id);
    let signalled = stop_server_process(session_id, record.as_ref());
    if let Some(port) = record.as_ref().and_then(|record| record.wda_port) {
        stop_wda_of(session_id, port);
    }
    forget_record(session_id);
    signalled
}

/// [`stop_server`] from async code: it blocks for up to ~15 s, so it runs on
/// the blocking pool instead of stalling a runtime worker.
pub async fn stop_server_async(session_id: &str) -> Option<u32> {
    let session_id = session_id.to_string();
    tokio::task::spawn_blocking(move || stop_server(&session_id))
        .await
        .ok()
        .flatten()
}

/// Restart a session's Appium server, preserving the session's identity.
///
/// This is the recovery path M1.e specifies and M3.a exercises: the desktop
/// session id, its endpoint, and the applications running inside the login
/// session are all untouched — only the server process is replaced. The old
/// process is terminated first (and waited for) whether it was healthy, wedged,
/// or already dead, so the port is free before the replacement binds it.
pub async fn restart_server(
    session_id: &str,
    endpoint: &str,
    log_path: &std::path::Path,
    host_pid: u32,
) -> Result<AppiumServerRecord> {
    let previous = load_record(session_id);
    let restart_count = previous.as_ref().map(|r| r.restart_count + 1).unwrap_or(1);

    if let Some(previous) = &previous {
        stop_pid(session_id, previous, true).await;
    }
    forget_record(session_id);

    // The listening socket can outlive the process for a moment; wait for the
    // port to actually close so the new server is not mistaken for the old one
    // by its own readiness probe.
    let address = super::appium_server::parse_endpoint(endpoint)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::net::TcpStream::connect((address.host.as_str(), address.port)).is_ok()
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    start_server(session_id, endpoint, restart_count, log_path, host_pid).await
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A verbatim excerpt of what `GET /session/{id}/source` returned for the
    /// AppKit fixture on macOS 26.5 / arm64 with Mac2 4.3.5, trimmed to the
    /// window subtree plus one menu-bar node.
    const FIXTURE_SOURCE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<XCUIElementTypeApplication elementType="2" identifier="" label="" title="Agent Harbor Test Fixture" enabled="false" selected="false" x="0" y="0" width="0" height="0">
    <XCUIElementTypeWindow elementType="4" identifier="" label="" title="Agent Harbor Test Fixture" enabled="false" selected="false" x="624" y="187" width="480" height="388">
        <XCUIElementTypeStaticText elementType="48" identifier="" value="Username" label="Username Label" title="" enabled="true" selected="false" x="645" y="250" width="98" height="26"></XCUIElementTypeStaticText>
        <XCUIElementTypeTextField elementType="49" identifier="" value="" label="Username" title="" placeholderValue="Username" enabled="true" selected="false" x="643" y="280" width="202" height="26"></XCUIElementTypeTextField>
        <XCUIElementTypeStaticText elementType="48" identifier="" value="Password" label="Password Label" title="" enabled="true" selected="false" x="645" y="320" width="98" height="26"></XCUIElementTypeStaticText>
        <XCUIElementTypeSecureTextField elementType="50" identifier="" value="" label="Password" title="" placeholderValue="Password" enabled="true" selected="false" x="643" y="350" width="202" height="26"></XCUIElementTypeSecureTextField>
        <XCUIElementTypeButton elementType="9" identifier="" label="Login" title="Login" enabled="true" selected="false" x="650" y="387" width="88" height="22"></XCUIElementTypeButton>
        <XCUIElementTypeButton elementType="9" identifier="" label="Disabled Action" title="Disabled Action" enabled="false" selected="false" x="760" y="387" width="118" height="22"></XCUIElementTypeButton>
        <XCUIElementTypeStaticText elementType="48" identifier="" value="Status: Ready" label="Status: Ready" title="" enabled="true" selected="false" x="645" y="430" width="298" height="26"></XCUIElementTypeStaticText>
    </XCUIElementTypeWindow>
    <XCUIElementTypeMenuBar elementType="55" identifier="" label="" title="" enabled="true" selected="false" x="0" y="0" width="1728" height="33"/>
</XCUIElementTypeApplication>"#;

    fn fixture_tree() -> AccessibilityNode {
        parse_mac2_source(FIXTURE_SOURCE, 10).expect("fixture source parses")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn mac2_source_normalizes_into_the_shared_read_node_contract() {
        let tree = fixture_tree();

        assert_eq!(tree.role, "application");
        assert_eq!(tree.name, "Agent Harbor Test Fixture");
        assert_eq!(tree.path, "/Agent_Harbor_Test_Fixture");

        let window = &tree.children[0];
        assert_eq!(window.role, "frame");
        assert_eq!(window.name, "Agent Harbor Test Fixture");
        assert_eq!(window.bounds, Some([624.0, 187.0, 480.0, 388.0]));

        let shape: Vec<(&str, &str)> =
            window.children.iter().map(|n| (n.role.as_str(), n.name.as_str())).collect();
        assert_eq!(
            shape,
            vec![
                ("label", "Username Label"),
                ("text", "Username"),
                ("label", "Password Label"),
                ("password text", "Password"),
                ("push button", "Login"),
                ("push button", "Disabled Action"),
                ("label", "Status: Ready"),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn secure_text_field_is_the_contract_password_role() {
        let tree = fixture_tree();
        let password = &tree.children[0].children[3];
        assert_eq!(password.role, "password text");
        assert_eq!(password.name, "Password");
        assert!(password.states.iter().any(|s| s == "enabled"));
        assert!(password.states.iter().any(|s| s == "focusable"));
    }

    /// `Window` and `Sheet` are distinct container roles and must not collapse
    /// into one. An earlier guard arm — `"Window" | "Sheet" if bare == "Window"`
    /// — made the `Sheet` alternative unreachable, so the mapping only worked
    /// because a later `"Sheet"` arm happened to catch it. Nothing covered
    /// either role, so the redundancy was invisible.
    #[test]
    #[serial_test::parallel(env)]
    fn window_and_sheet_normalize_to_distinct_roles() {
        assert_eq!(normalize_role("XCUIElementTypeWindow"), "frame");
        assert_eq!(normalize_role("XCUIElementTypeSheet"), "dialog");
        assert_eq!(normalize_role("XCUIElementTypeDialog"), "dialog");
        // The prefix is optional, and the fallback lowercases what it cannot map.
        assert_eq!(normalize_role("Window"), "frame");
        assert_eq!(
            normalize_role("XCUIElementTypeNotARealRole"),
            "notarealrole"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn disabled_controls_report_the_disabled_state() {
        let tree = fixture_tree();
        let window = &tree.children[0];
        let login = &window.children[4];
        let disabled = &window.children[5];

        assert_eq!(login.states, vec!["enabled", "focusable"]);
        assert_eq!(disabled.states, vec!["disabled", "focusable"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn golden_contract_required_roles_are_all_produced() {
        let roles = roles_in(&fixture_tree());
        for required in [
            "application",
            "frame",
            "text",
            "password text",
            "push button",
            "label",
        ] {
            assert!(
                roles.contains(required),
                "required role `{required}` missing; produced {roles:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn element_paths_use_absolute_child_indices() {
        let tree = fixture_tree();
        let window = &tree.children[0];
        assert_eq!(window.path, "/Agent_Harbor_Test_Fixture/frame[0]");
        assert_eq!(
            window.children[3].path,
            "/Agent_Harbor_Test_Fixture/frame[0]/password_text[3]"
        );
        assert_eq!(
            window.children[5].path,
            "/Agent_Harbor_Test_Fixture/frame[0]/push_button[5]"
        );
        // The index is the absolute position among the parent's children, not
        // a per-role counter: the two buttons are 4 and 5, not 0 and 1.
        assert_eq!(
            window.children[4].path,
            "/Agent_Harbor_Test_Fixture/frame[0]/push_button[4]"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn paths_convert_to_the_positional_xpath_mac2_evaluates() {
        // Mac2 resolves XPath with the application as the query root, so the
        // application segment contributes no step. Measured against the running
        // fixture: `/*[1]/*[4]` is the secure text field.
        let (xpath, role) =
            path_to_xcui_xpath("/Agent_Harbor_Test_Fixture/frame[0]/password_text[3]").unwrap();
        assert_eq!(xpath, "/*[1]/*[4]");
        assert_eq!(role.as_deref(), Some("password text"));

        let (xpath, role) = path_to_xcui_xpath("/Agent_Harbor_Test_Fixture/frame[0]").unwrap();
        assert_eq!(xpath, "/*[1]");
        assert_eq!(role.as_deref(), Some("frame"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn application_only_and_malformed_paths_are_rejected() {
        assert!(path_to_xcui_xpath("/Agent_Harbor_Test_Fixture").is_err());
        assert!(path_to_xcui_xpath("").is_err());
        assert!(path_to_xcui_xpath("/App/frame").is_err());
        assert!(path_to_xcui_xpath("/App/frame[x]").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn max_depth_truncates_the_tree() {
        let tree = parse_mac2_source(FIXTURE_SOURCE, 1).expect("parses");
        assert_eq!(tree.children.len(), 2);
        assert!(
            tree.children[0].children.is_empty(),
            "children past max-depth must be omitted"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn advertised_actions_are_the_ones_the_writer_dispatches() {
        let tree = fixture_tree();
        let window = &tree.children[0];
        assert_eq!(
            window.children[1].actions,
            vec!["click", "focus", "set_value"]
        );
        assert_eq!(window.children[4].actions, vec!["click", "focus"]);
        assert_eq!(window.children[0].actions, vec!["click"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn roles_agree_with_the_axuielement_reader() {
        // The two macOS readers must not disagree about the shared vocabulary.
        for (xcui, ax) in [
            ("XCUIElementTypeButton", "AXButton"),
            ("XCUIElementTypeStaticText", "AXStaticText"),
            ("XCUIElementTypeTextField", "AXTextField"),
            ("XCUIElementTypeWindow", "AXWindow"),
            ("XCUIElementTypeApplication", "AXApplication"),
            ("XCUIElementTypeCheckBox", "AXCheckBox"),
            ("XCUIElementTypeMenuBar", "AXMenuBar"),
            ("XCUIElementTypeSlider", "AXSlider"),
            ("XCUIElementTypeGroup", "AXGroup"),
        ] {
            assert_eq!(
                normalize_role(xcui),
                super::super::macos_substrate::normalize_role(ax),
                "`{xcui}` and `{ax}` must normalize to the same role"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn xml_entities_in_names_are_decoded() {
        let source = r#"<XCUIElementTypeApplication title="Bob&apos;s &quot;App&quot;" enabled="true" x="0" y="0" width="1" height="1">
            <XCUIElementTypeButton title="A &amp; B" enabled="true" x="0" y="0" width="1" height="1"/>
        </XCUIElementTypeApplication>"#;
        let tree = parse_mac2_source(source, 5).expect("parses");
        assert_eq!(tree.name, "Bob's \"App\"");
        assert_eq!(tree.children[0].name, "A & B");
        // The name must not leak into the XPath: paths are positional.
        let (xpath, _) = path_to_xcui_xpath(&tree.children[0].path).unwrap();
        assert_eq!(xpath, "/*[1]");
    }
}
