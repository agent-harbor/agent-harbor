// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop tree` — query the accessibility tree via Appium WebDriver.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_core::desktop_input::TreeVerb;
use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::Result;
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

#[derive(Args, Clone, Debug)]
pub struct TreeArgs {
    /// Target application name (optional, defaults to entire desktop)
    #[arg(long)]
    pub app: Option<String>,

    /// Maximum depth of the tree to return
    #[arg(long, default_value = "10")]
    pub max_depth: u32,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint (default: http://127.0.0.1:4723)
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

impl TreeArgs {
    pub async fn run(self) -> Result<()> {
        let tree = super::daemon_input::fetch_tree(
            TreeVerb::Tree,
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
            self.app.as_deref(),
            self.max_depth,
        )
        .await?;

        if self.json {
            println!("{}", serde_json::to_string_pretty(&tree)?);
        } else {
            render_human(&tree, 0);
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    async fn fetch_linux_tree(&self) -> Result<AccessibilityNode> {
        use appium_client::AppiumClient;

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;
        if target.is_mock() {
            return Ok(super::session::mock_tree(&target));
        }

        let client = AppiumClient::new(target.endpoint());

        // 1. Check Appium is reachable.
        client.check_status().await.map_err(|e| {
            anyhow::anyhow!(
                "Failed to reach Appium at {}: {}. \
                 Make sure Appium is running with the AT-SPI driver. \
                 Run 'ah desktop doctor --json' to check prerequisites.",
                target.endpoint(),
                e,
            )
        })?;

        let session_id = client.create_session(self.app.as_deref()).await?;

        // 3. Get the page source (accessibility tree XML).
        let source_result = client.get_source(&session_id).await;

        // 4. Delete the transient WebDriver session; the desktop lifecycle
        // session remains alive in the shared registry.
        let _ = client.delete_session(&session_id).await;

        let source = source_result?;

        // 5. Parse the XML/JSON source into our AccessibilityNode tree.
        parse_atspi_source(&source, self.max_depth)
    }
}

// ---------------------------------------------------------------------------
// Human-readable rendering
// ---------------------------------------------------------------------------

fn render_human(node: &AccessibilityNode, depth: usize) {
    let indent = "  ".repeat(depth);
    let states_str = if node.states.is_empty() {
        String::new()
    } else {
        format!(" [{}]", node.states.join(", "))
    };
    println!("{}{}: \"{}\"{}", indent, node.role, node.name, states_str);
    for child in &node.children {
        render_human(child, depth + 1);
    }
}

// ---------------------------------------------------------------------------
// Appium WebDriver client (lightweight, uses reqwest which is already a dep)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub(crate) mod appium_client {
    use anyhow::{Context, Result};

    /// Lightweight Appium WebDriver client.
    ///
    /// Speaks just enough of the W3C WebDriver protocol to create a
    /// session, fetch the page source, and tear the session down.
    pub struct AppiumClient {
        base_url: String,
        http: reqwest::Client,
    }

    #[derive(Debug, Clone)]
    pub(crate) struct CreatedSession {
        pub session_id: String,
        pub app_name: Option<String>,
    }

    #[derive(Debug, Clone)]
    pub(crate) struct ElementRect {
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
        pub managed_window_x: Option<f64>,
        pub managed_window_y: Option<f64>,
        pub managed_process_id: Option<u32>,
        pub managed_window_name: Option<String>,
    }

    impl ElementRect {
        pub(crate) fn center(&self) -> Result<(f64, f64)> {
            self.center_from(self.x, self.y, "screen")
        }

        pub(crate) fn managed_output_center(
            &self,
            window_origin: (f64, f64),
        ) -> Result<(f64, f64)> {
            let x = self.managed_window_x.ok_or_else(|| {
                anyhow::anyhow!("WebDriver did not return AH managed-window element geometry")
            })?;
            let y = self.managed_window_y.ok_or_else(|| {
                anyhow::anyhow!("WebDriver did not return AH managed-window element geometry")
            })?;
            let (x, y) = self.center_from(x, y, "managed-window")?;
            if !window_origin.0.is_finite() || !window_origin.1.is_finite() {
                anyhow::bail!("managed compositor returned an invalid window origin");
            }
            Ok((x + window_origin.0, y + window_origin.1))
        }

        fn center_from(&self, x: f64, y: f64, coordinate_space: &str) -> Result<(f64, f64)> {
            if !x.is_finite()
                || !y.is_finite()
                || !self.width.is_finite()
                || !self.height.is_finite()
                || self.width <= 0.0
                || self.height <= 0.0
            {
                anyhow::bail!(
                    "WebDriver returned an invalid {coordinate_space} element rectangle: {self:?}"
                );
            }
            Ok((x + self.width / 2.0, y + self.height / 2.0))
        }
    }

    impl AppiumClient {
        pub fn new(base_url: &str) -> Self {
            Self {
                base_url: base_url.trim_end_matches('/').to_string(),
                http: reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(30))
                    .build()
                    .expect("failed to build HTTP client"),
            }
        }

        /// GET /status — verify Appium is reachable.
        pub async fn check_status(&self) -> Result<()> {
            let url = format!("{}/status", self.base_url);
            let resp = self.http.get(&url).send().await.context("connecting to Appium")?;
            if !resp.status().is_success() {
                anyhow::bail!("Appium returned HTTP {}", resp.status());
            }
            Ok(())
        }

        /// Create a WebDriver session scoped to an already-running application.
        ///
        /// The Linux AT-SPI driver interprets a non-numeric `appium:app` value
        /// as a program to launch. CLI `--app` values are accessibility names,
        /// so resolve them through a temporary desktop-root session and attach
        /// the durable session by PID. Numeric targets attach without giving
        /// the WebDriver ownership of the application process.
        pub async fn create_session(&self, app: Option<&str>) -> Result<String> {
            let Some(app) = app else {
                return Ok(self.create_session_details("Root").await?.session_id);
            };
            let app = app.trim();
            if app.is_empty() {
                anyhow::bail!("target application name must not be empty");
            }

            let root_session = self.create_session_details("Root").await?.session_id;
            let resolved_pid = async {
                let source = self.get_source(&root_session).await?;
                let tree = super::parse_atspi_source(&source, 50)?;
                let app_path = running_application_path(&tree, app)?;
                let xpath = super::super::actions::path_to_xpath(&app_path);
                let element_id = self.find_element_by_xpath(&root_session, &xpath).await?;
                self.get_element_rect(&root_session, &element_id)
                    .await?
                    .managed_process_id
                    .filter(|pid| *pid > 0)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "WebDriver did not report a process ID for running application `{app}`"
                        )
                    })
            }
            .await;
            let _ = self.delete_session(&root_session).await;

            let pid = resolved_pid?;
            self.create_session_details(&pid.to_string())
                .await
                .with_context(|| {
                    format!("attaching to running application `{app}` (process {pid})")
                })
                .map(|session| session.session_id)
        }

        /// POST /session for a driver-native target (`Root` or a numeric PID).
        async fn create_session_details(&self, target: &str) -> Result<CreatedSession> {
            let url = format!("{}/session", self.base_url);
            let body = create_session_payload(target);

            let resp = self
                .http
                .post(&url)
                .json(&body)
                .send()
                .await
                .context("creating Appium session")?;

            let status = resp.status();
            let resp_body: serde_json::Value =
                resp.json().await.context("parsing create-session response")?;

            if !status.is_success() {
                let msg = resp_body["value"]["message"].as_str().unwrap_or("unknown error");
                anyhow::bail!("Appium create-session failed (HTTP {}): {}", status, msg);
            }

            let session_id =
                resp_body["value"]["sessionId"].as_str().map(|s| s.to_string()).ok_or_else(
                    || anyhow::anyhow!("No sessionId in create-session response: {}", resp_body),
                )?;
            let app_name = resp_body["value"]["capabilities"]["app"].as_str().map(str::to_string);

            Ok(CreatedSession {
                session_id,
                app_name,
            })
        }

        /// GET /session/{id}/source — retrieve the accessibility tree.
        pub async fn get_source(&self, session_id: &str) -> Result<String> {
            let url = format!("{}/session/{}/source", self.base_url, session_id);
            let resp = self.http.get(&url).send().await.context("getting page source")?;

            let status = resp.status();
            let resp_body: serde_json::Value =
                resp.json().await.context("parsing source response")?;

            if !status.is_success() {
                let msg = resp_body["value"]["message"].as_str().unwrap_or("unknown error");
                anyhow::bail!("Appium get-source failed (HTTP {}): {}", status, msg);
            }

            resp_body["value"]
                .as_str()
                .map(|s| s.to_string())
                .ok_or_else(|| anyhow::anyhow!("No string value in source response: {}", resp_body))
        }

        /// DELETE /session/{id} — tear down the session.
        pub async fn delete_session(&self, session_id: &str) -> Result<()> {
            let url = format!("{}/session/{}", self.base_url, session_id);
            let _ = self.http.delete(&url).send().await;
            Ok(())
        }

        /// POST /session/{id}/element — find an element by XPath.
        ///
        /// Returns the WebDriver element ID (the `ELEMENT` or
        /// `element-6066-...` key from the response).
        pub async fn find_element_by_xpath(&self, session_id: &str, xpath: &str) -> Result<String> {
            let url = format!("{}/session/{}/element", self.base_url, session_id);
            let body = serde_json::json!({
                "using": "xpath",
                "value": xpath,
            });

            let resp = self
                .http
                .post(&url)
                .json(&body)
                .send()
                .await
                .context("finding element by XPath")?;

            let status = resp.status();
            let resp_body: serde_json::Value =
                resp.json().await.context("parsing find-element response")?;

            if !status.is_success() {
                let msg = resp_body["value"]["message"].as_str().unwrap_or("element not found");
                anyhow::bail!(
                    "Find element failed (HTTP {}) for xpath '{}': {}",
                    status,
                    xpath,
                    msg
                );
            }

            // The element ID is in value.ELEMENT or value.element-6066-...
            let value = &resp_body["value"];
            if let Some(obj) = value.as_object() {
                // Try the W3C key first, then the legacy ELEMENT key.
                for key in obj.keys() {
                    if key.starts_with("element-") || key == "ELEMENT" {
                        if let Some(id) = obj[key].as_str() {
                            return Ok(id.to_string());
                        }
                    }
                }
            }

            anyhow::bail!("No element ID in find-element response: {}", resp_body)
        }

        /// POST /session/{id}/element/{elementId}/click — click an element.
        pub async fn click_element(&self, session_id: &str, element_id: &str) -> Result<()> {
            let url = format!(
                "{}/session/{}/element/{}/click",
                self.base_url, session_id, element_id
            );
            let body = serde_json::json!({});

            let resp = self.http.post(&url).json(&body).send().await.context("clicking element")?;

            let status = resp.status();
            if !status.is_success() {
                let resp_body: serde_json::Value =
                    resp.json().await.unwrap_or(serde_json::json!({}));
                let msg = resp_body["value"]["message"].as_str().unwrap_or("click failed");
                anyhow::bail!("Click failed (HTTP {}): {}", status, msg);
            }

            Ok(())
        }

        /// GET /session/{id}/element/{elementId}/rect — retrieve screen bounds.
        pub async fn get_element_rect(
            &self,
            session_id: &str,
            element_id: &str,
        ) -> Result<ElementRect> {
            let url = format!(
                "{}/session/{}/element/{}/rect",
                self.base_url, session_id, element_id
            );
            let resp = self.http.get(&url).send().await.context("getting element rectangle")?;
            let status = resp.status();
            let body: serde_json::Value =
                resp.json().await.context("parsing element-rectangle response")?;
            if !status.is_success() {
                let message =
                    body["value"]["message"].as_str().unwrap_or("element rectangle unavailable");
                anyhow::bail!("Get element rect failed (HTTP {status}): {message}");
            }
            let value = &body["value"];
            let number = |name: &str| {
                value[name].as_f64().ok_or_else(|| {
                    anyhow::anyhow!("No numeric {name} in element-rectangle response: {body}")
                })
            };
            Ok(ElementRect {
                x: number("x")?,
                y: number("y")?,
                width: number("width")?,
                height: number("height")?,
                managed_window_x: value["ah:windowX"].as_f64(),
                managed_window_y: value["ah:windowY"].as_f64(),
                managed_process_id: value["ah:processId"]
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok()),
                managed_window_name: value["ah:windowName"].as_str().map(str::to_string),
            })
        }

        /// POST /session/{id}/element/{elementId}/value — send keys to an element.
        pub async fn send_keys_to_element(
            &self,
            session_id: &str,
            element_id: &str,
            text: &str,
        ) -> Result<()> {
            let url = format!(
                "{}/session/{}/element/{}/value",
                self.base_url, session_id, element_id
            );
            let body = serde_json::json!({
                "text": text,
            });

            let resp = self
                .http
                .post(&url)
                .json(&body)
                .send()
                .await
                .context("sending keys to element")?;

            let status = resp.status();
            if !status.is_success() {
                let resp_body: serde_json::Value =
                    resp.json().await.unwrap_or(serde_json::json!({}));
                let msg = resp_body["value"]["message"].as_str().unwrap_or("send keys failed");
                anyhow::bail!("Send keys to element failed (HTTP {}): {}", status, msg);
            }

            Ok(())
        }

        /// POST /session/{id}/actions — send keys globally using W3C Actions API.
        pub async fn send_keys(&self, session_id: &str, text: &str) -> Result<()> {
            let actions: Vec<serde_json::Value> = text
                .chars()
                .flat_map(|c| {
                    let s = c.to_string();
                    vec![
                        serde_json::json!({ "type": "keyDown", "value": s }),
                        serde_json::json!({ "type": "keyUp", "value": s }),
                    ]
                })
                .collect();

            let payload = serde_json::json!({
                "actions": [{
                    "type": "key",
                    "id": "keyboard",
                    "actions": actions,
                }]
            });

            self.perform_actions(session_id, &payload).await
        }

        /// POST /session/{id}/actions — perform W3C Actions (generic).
        pub async fn perform_actions(
            &self,
            session_id: &str,
            payload: &serde_json::Value,
        ) -> Result<()> {
            let url = format!("{}/session/{}/actions", self.base_url, session_id);

            let resp =
                self.http.post(&url).json(payload).send().await.context("performing actions")?;

            let status = resp.status();
            if !status.is_success() {
                let resp_body: serde_json::Value =
                    resp.json().await.unwrap_or(serde_json::json!({}));
                let msg = resp_body["value"]["message"].as_str().unwrap_or("actions failed");
                anyhow::bail!("Perform actions failed (HTTP {}): {}", status, msg);
            }

            Ok(())
        }
    }

    pub(super) fn running_application_path(
        root: &super::AccessibilityNode,
        requested: &str,
    ) -> Result<String> {
        let mut applications = Vec::new();
        collect_applications(root, &mut applications);

        let requested_lower = requested.to_lowercase();
        let exact = applications
            .iter()
            .copied()
            .filter(|node| node.name.to_lowercase() == requested_lower)
            .collect::<Vec<_>>();
        let candidates = if exact.is_empty() {
            applications
                .iter()
                .copied()
                .filter(|node| node.name.to_lowercase().contains(&requested_lower))
                .collect::<Vec<_>>()
        } else {
            exact
        };

        match candidates.as_slice() {
            [application] => Ok(application.path.clone()),
            [] => {
                let running = applications
                    .iter()
                    .map(|node| node.name.as_str())
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<_>>();
                anyhow::bail!(
                    "no running accessibility application matches `{requested}`; running: {}",
                    if running.is_empty() {
                        "(none)".to_string()
                    } else {
                        running.join(", ")
                    }
                )
            }
            matches => {
                let matched =
                    matches.iter().map(|node| node.name.as_str()).collect::<Vec<_>>().join(", ");
                anyhow::bail!(
                    "running accessibility application name `{requested}` is ambiguous; matches: {matched}"
                )
            }
        }
    }

    fn collect_applications<'a>(
        node: &'a super::AccessibilityNode,
        applications: &mut Vec<&'a super::AccessibilityNode>,
    ) {
        if node.role.eq_ignore_ascii_case("application") {
            applications.push(node);
        }
        for child in &node.children {
            collect_applications(child, applications);
        }
    }

    pub(super) fn create_session_payload(target: &str) -> serde_json::Value {
        serde_json::json!({
            "capabilities": {
                "alwaysMatch": {
                    "platformName": "linux",
                    "appium:automationName": "linux",
                    "appium:app": target,
                },
            },
        })
    }
}

// ---------------------------------------------------------------------------
// AT-SPI XML parser
// ---------------------------------------------------------------------------

/// Parse the XML source returned by the Appium AT-SPI driver into an
/// [`AccessibilityNode`] tree.
///
/// The AT-SPI driver returns XML like:
/// ```xml
/// <node role="application" name="Firefox" ...>
///   <node role="frame" name="Main Window" ...>
///     <node role="push button" name="OK" .../>
///   </node>
/// </node>
/// ```
///
/// We walk the XML and build the tree up to `max_depth` levels.
#[cfg(target_os = "linux")]
pub(crate) fn parse_atspi_source(
    source: &str,
    max_depth: u32,
) -> anyhow::Result<AccessibilityNode> {
    // If the source looks like JSON, try parsing it directly.
    let trimmed = source.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return Ok(serde_json::from_str(trimmed)?);
    }

    // Otherwise treat it as XML from the AT-SPI driver.
    parse_xml_tree(trimmed, max_depth)
}

/// Minimal XML parser for AT-SPI source.
///
/// Rather than pulling in a full XML crate, we use a lightweight
/// recursive-descent approach that handles the subset of XML produced
/// by the Appium Linux driver.  The driver emits a single root element
/// with nested child elements; attributes carry the node metadata.
#[cfg(target_os = "linux")]
fn parse_xml_tree(xml: &str, max_depth: u32) -> anyhow::Result<AccessibilityNode> {
    // Find the first opening tag.
    let Some(tag_start) = xml.find('<') else {
        anyhow::bail!("no XML element found in AT-SPI source");
    };

    // Skip XML declarations and processing instructions.
    let working = &xml[tag_start..];
    let working = skip_xml_prolog(working);

    parse_element(working, "/", 0, max_depth)
        .map(|(node, _)| node)
        .ok_or_else(|| anyhow::anyhow!("failed to parse root XML element"))
}

/// Skip `<?xml ... ?>` and similar processing instructions.
#[cfg(target_os = "linux")]
fn skip_xml_prolog(s: &str) -> &str {
    let mut rest = s;
    loop {
        let trimmed = rest.trim_start();
        if trimmed.starts_with("<?") {
            if let Some(end) = trimmed.find("?>") {
                rest = &trimmed[end + 2..];
                continue;
            }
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

/// Parse a single XML element and its children.
///
/// Returns `(node, remaining_input)` or `None` if no element is found.
#[cfg(target_os = "linux")]
fn parse_element<'a>(
    input: &'a str,
    parent_path: &str,
    depth: u32,
    max_depth: u32,
) -> Option<(AccessibilityNode, &'a str)> {
    let s = input.trim_start();
    if !s.starts_with('<') || s.starts_with("</") {
        return None;
    }

    // Find the end of the opening tag.
    let tag_end = s.find('>')?;
    let self_closing = s[..tag_end].ends_with('/');

    let tag_content = if self_closing {
        &s[1..tag_end - 1]
    } else {
        &s[1..tag_end]
    };

    // Extract tag name (first whitespace-delimited token).
    let tag_name = tag_content.split_whitespace().next().unwrap_or("node");

    // Extract attributes.
    let attrs = parse_xml_attributes(tag_content);
    let role = role_from_tag_and_attrs(tag_name, &attrs);

    let name = attrs
        .iter()
        .find(|(k, _)| *k == "name" || *k == "text" || *k == "content-desc")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();

    let path = if parent_path == "/" {
        format!("/{}", tag_name)
    } else {
        format!("{}/{}", parent_path, tag_name)
    };

    let value = attrs.iter().find(|(k, _)| *k == "value").map(|(_, v)| v.clone());

    let text = attrs.iter().find(|(k, _)| *k == "text").map(|(_, v)| v.clone());

    let bounds = parse_bounds_attr(&attrs);

    let mut rest = &s[tag_end + 1..];
    let mut children = Vec::new();

    if !self_closing {
        // Parse children until we hit the closing tag.
        if depth < max_depth {
            let mut child_index: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();

            while let Some((mut child, after)) = parse_element(rest, &path, depth + 1, max_depth) {
                // Make paths unique by appending indices.
                let idx = child_index.entry(child.role.clone()).or_insert(0);
                let base = child.path.clone();
                child.path = format!("{}[{}]", base, idx);
                *child_index.get_mut(&child.role).unwrap() += 1;

                children.push(child);
                rest = after;
            }
        }

        // Skip to closing tag.
        let close_tag = format!("</{}>", tag_name);
        if let Some(pos) = rest.find(&close_tag) {
            rest = &rest[pos + close_tag.len()..];
        } else {
            // Closing tag may use a different pattern; skip past next '>'.
            if let Some(pos) = rest.find('>') {
                rest = &rest[pos + 1..];
            }
        }
    }

    let node = AccessibilityNode {
        path,
        role,
        name,
        states: vec![],
        value,
        text,
        bounds,
        actions: vec![],
        children,
    };

    Some((node, rest))
}

#[cfg(target_os = "linux")]
fn role_from_tag_and_attrs(tag_name: &str, attrs: &[(String, String)]) -> String {
    let attr_role = attrs
        .iter()
        .find(|(k, _)| *k == "role")
        .map(|(_, v)| v.clone())
        .or_else(|| attrs.iter().find(|(k, _)| *k == "class").map(|(_, v)| v.clone()));
    let tag_role = tag_name.replace('_', " ");

    match attr_role {
        Some(role) if !role.chars().all(|c| c.is_ascii_digit()) => role,
        Some(role) if tag_name == "node" || tag_name == "accessible" => role,
        _ => tag_role,
    }
}

/// Parse XML attributes from a tag body string.
///
/// Handles both `attr="value"` and `attr='value'` forms.
///
/// Shared with the macOS Mac2 reader (`macos_appium`, compiled only on macOS,
/// which is why this is not an intra-doc link): both drivers
/// return a machine-generated attribute-only document, so the lexical layer is
/// identical even though the per-platform semantics above it are not.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn parse_xml_attributes(tag_body: &str) -> Vec<(String, String)> {
    let chars = tag_body.char_indices();

    // Skip tag name, then parse attributes from the remainder.
    for (i, c) in chars {
        if c.is_whitespace() {
            return parse_attrs_from(&tag_body[i..]);
        }
    }

    Vec::new()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn parse_attrs_from(s: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut rest = s;

    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }

        // Find '='
        let Some(eq_pos) = rest.find('=') else {
            break;
        };
        let key = rest[..eq_pos].trim();
        rest = rest[eq_pos + 1..].trim_start();

        // Value is quoted.
        let quote = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => q,
            _ => break,
        };
        rest = &rest[1..];
        let Some(end) = rest.find(quote) else {
            break;
        };
        let value = xml_unescape(&rest[..end]);
        attrs.push((key.to_string(), value));
        rest = &rest[end + 1..];
    }

    attrs
}

/// Basic XML entity unescaping.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Try to parse a `bounds` attribute like `[x,y][w,h]` or `x,y,w,h`.
#[cfg(target_os = "linux")]
fn parse_bounds_attr(attrs: &[(String, String)]) -> Option<[f64; 4]> {
    let raw = attrs.iter().find(|(k, _)| *k == "bounds").map(|(_, v)| v.as_str())?;

    // Format: "[x1,y1][x2,y2]" (Android-style) or "x,y,w,h"
    let nums: Vec<f64> = raw
        .replace(['[', ']'], ",")
        .split(',')
        .filter_map(|s| s.trim().parse::<f64>().ok())
        .collect();

    if nums.len() >= 4 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::*;

    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = std::path::PathBuf::from("target/test-logs/ah-cli/desktop-tree");
            std::fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!("{name}-{stamp}.log"));
            let file = std::fs::File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            use std::io::Write;
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write;
                let _ = self.file.flush();
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_simple_xml() {
        let xml = r#"<application name="Test" role="application">
            <frame name="Main" role="frame">
                <button name="OK" role="push button"/>
            </frame>
        </application>"#;

        let node = parse_atspi_source(xml, 10).expect("should parse");
        assert_eq!(node.role, "application");
        assert_eq!(node.name, "Test");
        assert_eq!(node.children.len(), 1);

        let frame = &node.children[0];
        assert_eq!(frame.role, "frame");
        assert_eq!(frame.name, "Main");
        assert_eq!(frame.children.len(), 1);

        let button = &frame.children[0];
        assert_eq!(button.role, "push button");
        assert_eq!(button.name, "OK");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_json_fallback() {
        let json = r#"{
            "path": "/app",
            "role": "application",
            "name": "Test",
            "states": ["enabled"],
            "actions": [],
            "children": []
        }"#;

        let node = parse_atspi_source(json, 10).expect("should parse JSON");
        assert_eq!(node.role, "application");
        assert_eq!(node.name, "Test");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_numeric_atspi_roles_use_element_name() {
        let xml = r#"<desktop_frame name="main" role="14">
            <application name="Chromium" role="75">
                <push_button name="Reload" role="42"/>
            </application>
        </desktop_frame>"#;

        let node = parse_atspi_source(xml, 10).expect("should parse numeric AT-SPI roles");
        assert_eq!(node.role, "desktop frame");
        assert_eq!(node.children[0].role, "application");
        assert_eq!(node.children[0].children[0].role, "push button");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_max_depth_limits_children() {
        let xml = r#"<app role="application" name="Deep">
            <frame role="frame" name="F1">
                <panel role="panel" name="P1">
                    <button role="button" name="B1"/>
                </panel>
            </frame>
        </app>"#;

        let node = parse_atspi_source(xml, 1).expect("should parse");
        assert_eq!(node.role, "application");
        // At depth 0 we parse children (depth 1), but depth-1 children
        // should have no further children since max_depth=1.
        assert_eq!(node.children.len(), 1);
        let frame = &node.children[0];
        assert!(
            frame.children.is_empty(),
            "children beyond max_depth should be omitted"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_xml_prolog_skipped() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <app role="application" name="WithProlog">
            <button role="push button" name="Click"/>
        </app>"#;

        let node = parse_atspi_source(xml, 10).expect("should parse with prolog");
        assert_eq!(node.role, "application");
        assert_eq!(node.name, "WithProlog");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_xml_unescape() {
        assert_eq!(xml_unescape("a &amp; b"), "a & b");
        assert_eq!(xml_unescape("&lt;tag&gt;"), "<tag>");
        assert_eq!(xml_unescape("&quot;hi&apos;"), "\"hi'");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_session_payload_uses_only_driver_native_targets() {
        let payload = appium_client::create_session_payload("Root");
        assert_eq!(
            payload["capabilities"]["alwaysMatch"]["appium:app"].as_str(),
            Some("Root")
        );

        let payload = appium_client::create_session_payload("4242");
        assert_eq!(
            payload["capabilities"]["alwaysMatch"]["appium:app"].as_str(),
            Some("4242")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn running_application_resolution_prefers_exact_and_rejects_unsafe_matches() {
        let mut log =
            TestLog::new("running_application_resolution_prefers_exact_and_rejects_unsafe_matches");
        let source = r#"<desktop_frame name="main">
            <application name="Browser"/>
            <application name="Browser Beta"/>
            <application name="Bob&apos;s &quot;Browser&quot;"/>
        </desktop_frame>"#;
        let tree = parse_atspi_source(source, 10).expect("parse application tree");

        let exact = appium_client::running_application_path(&tree, "browser")
            .expect("case-insensitive exact match");
        log.record(format!("exact path: {exact}"));
        assert_eq!(exact, "/desktop_frame/application[0]");

        let quoted = appium_client::running_application_path(&tree, "Bob's \"Browser\"")
            .expect("quoted application name");
        log.record(format!("quoted path: {quoted}"));
        assert_eq!(quoted, "/desktop_frame/application[2]");
        assert!(
            !quoted.contains("Bob") && !quoted.contains('\'') && !quoted.contains('"'),
            "the XPath source path must not interpolate the application name"
        );

        let ambiguous = appium_client::running_application_path(&tree, "Brows")
            .expect_err("substring matching multiple applications must fail");
        log.record(format!("ambiguous error: {ambiguous:#}"));
        assert!(ambiguous.to_string().contains("is ambiguous"));

        let missing = appium_client::running_application_path(&tree, "Missing")
            .expect_err("missing application must fail");
        log.record(format!("missing error: {missing:#}"));
        assert!(missing.to_string().contains("no running accessibility application matches"));
    }
}
