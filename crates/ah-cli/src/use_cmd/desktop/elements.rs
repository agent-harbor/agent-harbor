// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {find,element,text,wait}` — element querying and filtering
//! via the accessibility tree.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_core::desktop_input::TreeVerb;
use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::Result;
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Find elements matching criteria
#[derive(Args, Clone, Debug)]
pub struct FindElementsArgs {
    /// Filter by accessibility role (e.g. "push button", "text")
    #[arg(long)]
    pub role: Option<String>,

    /// Filter by name/label (substring match)
    #[arg(long)]
    pub name: Option<String>,

    /// Filter by state (e.g. "enabled", "disabled", "focused")
    #[arg(long)]
    pub state: Option<String>,

    /// Target application name (optional, defaults to entire desktop)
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

/// Get details about a specific element
#[derive(Args, Clone, Debug)]
pub struct GetElementArgs {
    /// Element path (e.g., "/app/frame/button[0]")
    pub path: String,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

/// Get text content of an element
#[derive(Args, Clone, Debug)]
pub struct GetTextArgs {
    /// Element path
    pub path: String,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

/// Wait for a condition to be met in the accessibility tree
#[derive(Args, Clone, Debug)]
pub struct WaitArgs {
    /// Condition: "role:button,name:Save" or "path:/app/frame/dialog"
    pub condition: String,

    /// Timeout in seconds
    #[arg(long, default_value = "10")]
    pub timeout: u64,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

// ---------------------------------------------------------------------------
// Pure tree-walking logic (no network, easy to unit test)
// ---------------------------------------------------------------------------

/// A parsed wait/find condition.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementFilter {
    pub role: Option<String>,
    pub name: Option<String>,
    pub state: Option<String>,
    pub path: Option<String>,
}

impl ElementFilter {
    /// Parse a condition string like "role:button,name:Save" or "path:/app/frame/dialog".
    pub fn parse(condition: &str) -> Self {
        let mut filter = ElementFilter {
            role: None,
            name: None,
            state: None,
            path: None,
        };

        for part in condition.split(',') {
            let part = part.trim();
            if let Some((key, value)) = part.split_once(':') {
                let key = key.trim().to_lowercase();
                let value = value.trim().to_string();
                match key.as_str() {
                    "role" => filter.role = Some(value),
                    "name" => filter.name = Some(value),
                    "state" => filter.state = Some(value),
                    "path" => filter.path = Some(value),
                    _ => {}
                }
            }
        }

        filter
    }

    /// Build a filter from explicit CLI args.
    pub fn from_args(role: Option<&str>, name: Option<&str>, state: Option<&str>) -> Self {
        ElementFilter {
            role: role.map(|s| s.to_string()),
            name: name.map(|s| s.to_string()),
            state: state.map(|s| s.to_string()),
            path: None,
        }
    }

    /// Check if a node matches this filter.
    pub fn matches(&self, node: &AccessibilityNode) -> bool {
        if let Some(ref role) = self.role {
            if !node.role.eq_ignore_ascii_case(role) {
                return false;
            }
        }
        if let Some(ref name) = self.name {
            if !node.name.to_lowercase().contains(&name.to_lowercase()) {
                return false;
            }
        }
        if let Some(ref state) = self.state {
            let state_lower = state.to_lowercase();
            if !node.states.iter().any(|s| s.to_lowercase() == state_lower) {
                return false;
            }
        }
        if let Some(ref path) = self.path {
            if node.path != *path {
                return false;
            }
        }
        true
    }
}

/// Recursively find all nodes matching a filter.
pub fn find_matching_nodes<'a>(
    node: &'a AccessibilityNode,
    filter: &ElementFilter,
) -> Vec<&'a AccessibilityNode> {
    let mut results = Vec::new();
    find_matching_recursive(node, filter, &mut results);
    results
}

fn find_matching_recursive<'a>(
    node: &'a AccessibilityNode,
    filter: &ElementFilter,
    results: &mut Vec<&'a AccessibilityNode>,
) {
    if filter.matches(node) {
        results.push(node);
    }
    for child in &node.children {
        find_matching_recursive(child, filter, results);
    }
}

/// Navigate to a specific node by path.
///
/// Path format: segments separated by `/`, each segment is `role[index]` or
/// just `role`. The leading `/` is optional.
pub fn get_node_by_path<'a>(
    root: &'a AccessibilityNode,
    path: &str,
) -> Option<&'a AccessibilityNode> {
    // If the path matches the root exactly, return it.
    if root.path == path {
        return Some(root);
    }

    // Recursive search: look through the entire tree for a node whose
    // `.path` field matches the requested path exactly.
    fn search<'a>(node: &'a AccessibilityNode, target: &str) -> Option<&'a AccessibilityNode> {
        if node.path == target {
            return Some(node);
        }
        for child in &node.children {
            if let Some(found) = search(child, target) {
                return Some(found);
            }
        }
        None
    }

    search(root, path)
}

/// Get the text content of a node — tries `text`, then `value`, then `name`.
pub fn get_node_text(node: &AccessibilityNode) -> &str {
    if let Some(ref t) = node.text {
        if !t.is_empty() {
            return t;
        }
    }
    if let Some(ref v) = node.value {
        if !v.is_empty() {
            return v;
        }
    }
    &node.name
}

/// Strip children from a node clone (for single-element display).
fn node_without_children(node: &AccessibilityNode) -> AccessibilityNode {
    AccessibilityNode {
        path: node.path.clone(),
        role: node.role.clone(),
        name: node.name.clone(),
        states: node.states.clone(),
        value: node.value.clone(),
        text: node.text.clone(),
        bounds: node.bounds,
        actions: node.actions.clone(),
        children: vec![],
    }
}

/// Maximum accessibility-tree depth walked by the read verbs.
///
/// Matches the Linux AT-SPI parser's cap so a tree fetched on macOS and one
/// fetched on Linux truncate at the same place.
const DEFAULT_TREE_DEPTH: u32 = 50;

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl FindElementsArgs {
    pub async fn run(self) -> Result<()> {
        {
            let tree = self.fetch_tree().await?;
            let filter = ElementFilter::from_args(
                self.role.as_deref(),
                self.name.as_deref(),
                self.state.as_deref(),
            );

            let matches = find_matching_nodes(&tree, &filter);

            if self.json {
                let stripped: Vec<AccessibilityNode> =
                    matches.iter().map(|n| node_without_children(n)).collect();
                println!("{}", serde_json::to_string_pretty(&stripped)?);
            } else if matches.is_empty() {
                println!("No matching elements found.");
            } else {
                for node in &matches {
                    let states_str = if node.states.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", node.states.join(", "))
                    };
                    println!(
                        "{} — {}: \"{}\"{}",
                        node.path, node.role, node.name, states_str
                    );
                }
                println!("\n{} element(s) found.", matches.len());
            }
            Ok(())
        }
    }

    async fn fetch_tree(&self) -> Result<AccessibilityNode> {
        super::daemon_input::fetch_tree(
            TreeVerb::Find,
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
            self.app.as_deref(),
            DEFAULT_TREE_DEPTH,
        )
        .await
    }
}

impl GetElementArgs {
    pub async fn run(self) -> Result<()> {
        {
            let tree = self.fetch_tree().await?;
            match get_node_by_path(&tree, &self.path) {
                Some(node) => {
                    if self.json {
                        let stripped = node_without_children(node);
                        println!("{}", serde_json::to_string_pretty(&stripped)?);
                    } else {
                        println!("Path:    {}", node.path);
                        println!("Role:    {}", node.role);
                        println!("Name:    {}", node.name);
                        println!(
                            "States:  {}",
                            if node.states.is_empty() {
                                "(none)".to_string()
                            } else {
                                node.states.join(", ")
                            }
                        );
                        if let Some(ref v) = node.value {
                            println!("Value:   {}", v);
                        }
                        if let Some(ref t) = node.text {
                            println!("Text:    {}", t);
                        }
                        if let Some(ref b) = node.bounds {
                            println!("Bounds:  [{}, {}, {}, {}]", b[0], b[1], b[2], b[3]);
                        }
                        if !node.actions.is_empty() {
                            println!("Actions: {}", node.actions.join(", "));
                        }
                        println!("Children: {}", node.children.len());
                    }
                }
                None => {
                    anyhow::bail!("Element not found at path: {}", self.path);
                }
            }
            Ok(())
        }
    }

    async fn fetch_tree(&self) -> Result<AccessibilityNode> {
        super::daemon_input::fetch_tree(
            TreeVerb::Element,
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
            None,
            DEFAULT_TREE_DEPTH,
        )
        .await
    }
}

impl GetTextArgs {
    pub async fn run(self) -> Result<()> {
        {
            let tree = self.fetch_tree().await?;
            match get_node_by_path(&tree, &self.path) {
                Some(node) => {
                    println!("{}", get_node_text(node));
                }
                None => {
                    anyhow::bail!("Element not found at path: {}", self.path);
                }
            }
            Ok(())
        }
    }

    async fn fetch_tree(&self) -> Result<AccessibilityNode> {
        super::daemon_input::fetch_tree(
            TreeVerb::Text,
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
            None,
            DEFAULT_TREE_DEPTH,
        )
        .await
    }
}

impl WaitArgs {
    pub async fn run(self) -> Result<()> {
        {
            use std::time::{Duration, Instant};

            let filter = ElementFilter::parse(&self.condition);
            let deadline = Instant::now() + Duration::from_secs(self.timeout);
            let poll_interval = Duration::from_millis(500);

            loop {
                let tree = self.fetch_tree().await?;
                let matches = find_matching_nodes(&tree, &filter);

                if !matches.is_empty() {
                    if self.json {
                        let stripped: Vec<AccessibilityNode> =
                            matches.iter().map(|n| node_without_children(n)).collect();
                        println!("{}", serde_json::to_string_pretty(&stripped)?);
                    } else {
                        println!(
                            "Condition met: found {} matching element(s).",
                            matches.len()
                        );
                        for node in &matches {
                            let states_str = if node.states.is_empty() {
                                String::new()
                            } else {
                                format!(" [{}]", node.states.join(", "))
                            };
                            println!(
                                "  {} — {}: \"{}\"{}",
                                node.path, node.role, node.name, states_str
                            );
                        }
                    }
                    return Ok(());
                }

                if Instant::now() >= deadline {
                    anyhow::bail!(
                        "Timeout after {}s waiting for condition: {}",
                        self.timeout,
                        self.condition
                    );
                }

                tokio::time::sleep(poll_interval).await;
            }
        }
    }

    async fn fetch_tree(&self) -> Result<AccessibilityNode> {
        super::daemon_input::fetch_tree(
            TreeVerb::Wait,
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
            None,
            DEFAULT_TREE_DEPTH,
        )
        .await
    }
}

/// Linux tree fetch, exposed for the platform dispatch layer.
#[cfg(target_os = "linux")]
pub(crate) async fn fetch_tree_for_provider(
    explicit: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
) -> Result<AccessibilityNode> {
    fetch_tree_with_session(explicit, force_new, endpoint, app).await
}

#[cfg(target_os = "linux")]
async fn fetch_tree_with_session(
    explicit: Option<&str>,
    force_new: bool,
    endpoint: &str,
    app: Option<&str>,
) -> Result<AccessibilityNode> {
    use super::tree::appium_client::AppiumClient;

    let target =
        super::session::resolve_or_create_target_session(explicit, force_new, endpoint).await?;
    if target.is_mock() {
        return Ok(super::session::mock_tree(&target));
    }

    let client = AppiumClient::new(target.endpoint());
    client.check_status().await?;
    let session_id = client.create_session(app).await?;
    let source_result = client.get_source(&session_id).await;
    let _ = client.delete_session(&session_id).await;
    let source = source_result?;
    super::tree::parse_atspi_source(&source, 50)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> AccessibilityNode {
        AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "Test App".into(),
            states: vec!["enabled".into()],
            value: None,
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![AccessibilityNode {
                path: "/app/frame[0]".into(),
                role: "frame".into(),
                name: "Main Window".into(),
                states: vec!["enabled".into(), "focusable".into()],
                value: None,
                text: None,
                bounds: Some([0.0, 0.0, 800.0, 600.0]),
                actions: vec!["activate".into()],
                children: vec![
                    AccessibilityNode {
                        path: "/app/frame[0]/push button[0]".into(),
                        role: "push button".into(),
                        name: "Submit".into(),
                        states: vec!["enabled".into(), "focusable".into()],
                        value: None,
                        text: None,
                        bounds: Some([100.0, 200.0, 80.0, 30.0]),
                        actions: vec!["click".into()],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/frame[0]/push button[1]".into(),
                        role: "push button".into(),
                        name: "Cancel".into(),
                        states: vec!["disabled".into()],
                        value: None,
                        text: None,
                        bounds: Some([200.0, 200.0, 80.0, 30.0]),
                        actions: vec!["click".into()],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/frame[0]/text[0]".into(),
                        role: "text".into(),
                        name: "Username Entry".into(),
                        states: vec!["enabled".into(), "focusable".into(), "editable".into()],
                        value: Some("admin".into()),
                        text: Some("admin".into()),
                        bounds: Some([100.0, 100.0, 200.0, 24.0]),
                        actions: vec!["focus".into()],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/frame[0]/label[0]".into(),
                        role: "label".into(),
                        name: "Status".into(),
                        states: vec!["enabled".into()],
                        value: None,
                        text: Some("Ready".into()),
                        bounds: None,
                        actions: vec![],
                        children: vec![],
                    },
                ],
            }],
        }
    }

    // ---- ElementFilter::parse ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_condition_role_and_name() {
        let f = ElementFilter::parse("role:push button,name:Submit");
        assert_eq!(f.role.as_deref(), Some("push button"));
        assert_eq!(f.name.as_deref(), Some("Submit"));
        assert_eq!(f.state, None);
        assert_eq!(f.path, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_condition_path() {
        let f = ElementFilter::parse("path:/app/frame[0]/button[0]");
        assert_eq!(f.path.as_deref(), Some("/app/frame[0]/button[0]"));
        assert_eq!(f.role, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_condition_state() {
        let f = ElementFilter::parse("role:push button,state:disabled");
        assert_eq!(f.role.as_deref(), Some("push button"));
        assert_eq!(f.state.as_deref(), Some("disabled"));
    }

    // ---- find_matching_nodes ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_by_role() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(Some("push button"), None, None);
        let matches = find_matching_nodes(&tree, &filter);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].name, "Submit");
        assert_eq!(matches[1].name, "Cancel");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_by_role_and_state() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(Some("push button"), None, Some("disabled"));
        let matches = find_matching_nodes(&tree, &filter);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "Cancel");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_by_name_substring() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(None, Some("entry"), None);
        let matches = find_matching_nodes(&tree, &filter);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].role, "text");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_by_state_enabled() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(None, None, Some("editable"));
        let matches = find_matching_nodes(&tree, &filter);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "Username Entry");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_no_matches() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(Some("slider"), None, None);
        let matches = find_matching_nodes(&tree, &filter);
        assert!(matches.is_empty());
    }

    // ---- get_node_by_path ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_get_node_by_path_root() {
        let tree = sample_tree();
        let node = get_node_by_path(&tree, "/app");
        assert!(node.is_some());
        assert_eq!(node.unwrap().role, "application");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_get_node_by_path_deep() {
        let tree = sample_tree();
        let node = get_node_by_path(&tree, "/app/frame[0]/push button[0]");
        assert!(node.is_some());
        assert_eq!(node.unwrap().name, "Submit");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_get_node_by_path_not_found() {
        let tree = sample_tree();
        let node = get_node_by_path(&tree, "/app/frame[0]/nonexistent[0]");
        assert!(node.is_none());
    }

    // ---- get_node_text ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_get_node_text_prefers_text_field() {
        let tree = sample_tree();
        let label = get_node_by_path(&tree, "/app/frame[0]/label[0]").unwrap();
        assert_eq!(get_node_text(label), "Ready");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_get_node_text_falls_back_to_value() {
        let node = AccessibilityNode {
            path: "/test".into(),
            role: "slider".into(),
            name: "Volume".into(),
            states: vec![],
            value: Some("75".into()),
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![],
        };
        assert_eq!(get_node_text(&node), "75");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_get_node_text_falls_back_to_name() {
        let node = AccessibilityNode {
            path: "/test".into(),
            role: "push button".into(),
            name: "OK".into(),
            states: vec![],
            value: None,
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![],
        };
        assert_eq!(get_node_text(&node), "OK");
    }

    // ---- Role matching is case-insensitive ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_filter_role_case_insensitive() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(Some("Push Button"), None, None);
        let matches = find_matching_nodes(&tree, &filter);
        assert_eq!(matches.len(), 2);
    }

    // ---- State matching is case-insensitive ----

    #[test]
    #[serial_test::parallel(env)]
    fn test_filter_state_case_insensitive() {
        let tree = sample_tree();
        let filter = ElementFilter::from_args(None, None, Some("Enabled"));
        let matches = find_matching_nodes(&tree, &filter);
        // application, frame, Submit button, text entry, label = 5 nodes with "enabled"
        assert_eq!(matches.len(), 5);
    }
}
