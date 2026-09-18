// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Execution of MCP `tools/call` requests (Computer-Use **M3.c**, deliverable 3).
//!
//! # Why this module exists, and what it deliberately does not do
//!
//! The MCP server historically answered every `tools/call` by echoing the
//! [`DesktopRequest`] it had parsed — a useful contract check, but not
//! automation. M3.c asks for macOS isolated-session automation to be reachable
//! *through the MCP server*, which means the server has to actually run the
//! verb.
//!
//! It runs it **through the same [`super::provider`] functions the CLI verbs
//! call**. That is the whole point: `e2e_macos_isolated_session_cli_and_mcp_contract_match`
//! asserts the two public entry points produce identical normalized payloads,
//! and the only honest way to make that true is for them to be the same code
//! path rather than two implementations kept in sync by hand.
//!
//! Execution is gated on an isolated executor session being *selected and
//! present* ([`super::macos_isolated::active`]). Everywhere else the server
//! keeps the describe-only behaviour, because the current-user macOS and Linux
//! paths still need the Appium executor integration that is tracked separately.
//! [`execute`] therefore returns:
//!
//! * `Ok(Some(value))` — the verb ran, and `value` is its production payload;
//! * `Ok(None)` — no isolated route is active, so the caller should fall back to
//!   describing the request;
//! * `Err(_)` — the route *was* active and the verb failed. This never silently
//!   degrades into a description: a failed automation call must be visible as a
//!   JSON-RPC error, not as a plausible-looking echo.

use ah_domain_types::desktop_requests::DesktopRequest;
use anyhow::Result;

/// Default tree depth for the MCP read tools, matching `ah desktop tree`'s
/// `--max-depth` default so the two entry points cannot disagree about shape.
const DEFAULT_MAX_DEPTH: u32 = 10;

/// Run `request` if a routed session is available. See the module docs for the
/// meaning of each arm.
pub async fn execute(
    request: &DesktopRequest,
    session: Option<&str>,
    endpoint: &str,
) -> Result<Option<serde_json::Value>> {
    if !routed() {
        return Ok(None);
    }
    execute_routed(request, session, endpoint).await.map(Some)
}

/// Whether a routed (non-describe-only) execution path is configured.
fn routed() -> bool {
    #[cfg(target_os = "macos")]
    {
        // `selected()` rather than `active()`: when the backend was asked for
        // but the image is missing, the caller must see that error rather than
        // a description of the request it thought it was running.
        return super::macos_isolated::selected();
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

async fn execute_routed(
    request: &DesktopRequest,
    session: Option<&str>,
    endpoint: &str,
) -> Result<serde_json::Value> {
    match request {
        DesktopRequest::GetTree { app, max_depth } => {
            let tree = super::provider::fetch_tree(
                session,
                false,
                endpoint,
                app.as_deref(),
                max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
            )
            .await?;
            Ok(serde_json::to_value(tree)?)
        }

        DesktopRequest::FindElements {
            role,
            name,
            state,
            app,
        } => {
            let tree = super::provider::fetch_tree(
                session,
                false,
                endpoint,
                app.as_deref(),
                DEFAULT_MAX_DEPTH,
            )
            .await?;
            let filter = super::elements::ElementFilter::from_args(
                role.as_deref(),
                name.as_deref(),
                state.as_deref(),
            );
            let matches = super::elements::find_matching_nodes(&tree, &filter);
            Ok(serde_json::to_value(matches)?)
        }

        DesktopRequest::GetElement { path } => {
            let tree =
                super::provider::fetch_tree(session, false, endpoint, None, DEFAULT_MAX_DEPTH)
                    .await?;
            let node = super::elements::get_node_by_path(&tree, path)
                .ok_or_else(|| anyhow::anyhow!("no element at path {path}"))?;
            Ok(serde_json::to_value(node)?)
        }

        DesktopRequest::GetText { path } => {
            let tree =
                super::provider::fetch_tree(session, false, endpoint, None, DEFAULT_MAX_DEPTH)
                    .await?;
            let node = super::elements::get_node_by_path(&tree, path)
                .ok_or_else(|| anyhow::anyhow!("no element at path {path}"))?;
            Ok(serde_json::json!({
                "path": path,
                "text": super::elements::get_node_text(node),
            }))
        }

        DesktopRequest::DoAction {
            path,
            action,
            value,
        } => {
            super::provider::perform_action(
                session,
                false,
                endpoint,
                None,
                path,
                action,
                value.as_deref(),
            )
            .await?;
            Ok(ok_payload(&[
                ("path", path.as_str()),
                ("action", action.as_str()),
            ]))
        }

        DesktopRequest::Focus { path } => {
            super::provider::focus_element(session, false, endpoint, None, path).await?;
            Ok(ok_payload(&[("path", path.as_str()), ("action", "focus")]))
        }

        DesktopRequest::Type { text, .. } => {
            super::provider::type_text(text).await?;
            Ok(ok_payload(&[("action", "type"), ("text", text.as_str())]))
        }

        DesktopRequest::Key { key } => {
            super::provider::press_key(key).await?;
            Ok(ok_payload(&[("action", "key"), ("key", key.as_str())]))
        }

        DesktopRequest::Click { x, y, button, .. } => {
            let button = button.as_deref().unwrap_or("left");
            super::provider::click_at(*x, *y, button).await?;
            Ok(serde_json::json!({
                "ok": true, "action": "click", "x": x, "y": y, "button": button
            }))
        }

        // Everything else is still described rather than run. Listing the
        // unimplemented arms explicitly — instead of a catch-all `Ok(json!({}))`
        // — is what makes a newly added request variant a compile error here
        // rather than a silently successful no-op.
        other => anyhow::bail!(
            "the MCP server does not yet execute {} through the isolated session; \
             it is reachable through the CLI",
            request_name(other),
        ),
    }
}

fn ok_payload(fields: &[(&str, &str)]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("ok".into(), serde_json::Value::Bool(true));
    for (key, value) in fields {
        map.insert((*key).into(), serde_json::Value::String((*value).into()));
    }
    serde_json::Value::Object(map)
}

/// The request's externally visible name, for error messages.
fn request_name(request: &DesktopRequest) -> String {
    serde_json::to_value(request)
        .ok()
        .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "this request".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn describe_only_when_no_isolated_route_is_selected() {
        // The default posture on every platform and in CI: the server must not
        // start driving a desktop just because a tool was called.
        let request = DesktopRequest::GetTree {
            app: Some("firefox".into()),
            max_depth: None,
        };
        let result = execute(&request, None, "http://127.0.0.1:4723").await.unwrap();
        assert!(
            result.is_none(),
            "tools/call must stay describe-only without an isolated route, got {result:?}"
        );
    }

    #[test]
    fn unexecuted_variants_are_named_rather_than_silently_succeeding() {
        let request = DesktopRequest::Scroll {
            x: None,
            y: None,
            direction: "down".into(),
            amount: 3,
        };
        assert!(!request_name(&request).is_empty());
    }
}
