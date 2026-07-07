// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MCP tool definitions for desktop automation.
//!
//! Each tool maps to a [`DesktopRequest`] variant.  The schema objects are
//! suitable for inclusion in an MCP `tools/list` response.

use ah_domain_types::desktop_requests::DesktopRequest;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

/// Shared JSON-Schema fragment for the optional `motion` field on
/// `desktop_click` and `desktop_drag`. See
/// `ah-domain-types::desktop_cadence::MouseMotionOpts` for the
/// authoritative Rust type. Centralised here so the click and drag
/// schemas stay in lock-step. (Computer-Use M8.a, Phase D.)
static MOUSE_MOTION_SCHEMA: Lazy<serde_json::Value> = Lazy::new(|| {
    serde_json::json!({
        "type": "object",
        "description": "Optional bezier-curve mouse-motion options.",
        "properties": {
            "preset": { "type": "string", "enum": ["default", "quick", "careful"] },
            "curve": { "type": "string", "enum": ["bezier", "linear"] },
            "duration_ms": {
                "type": "array",
                "items": { "type": "integer" },
                "minItems": 2,
                "maxItems": 2,
                "description": "[min_ms, max_ms] total transit time"
            },
            "overshoot_rate": { "type": "number", "description": "Probability of overshoot-and-correct (0.0..1.0)" },
            "overshoot_max_px": { "type": "integer", "description": "Maximum overshoot distance past target (px)" },
            "endpoint_jitter_px": { "type": "integer", "description": "Gaussian sigma for endpoint jitter (px)" }
        }
    })
});

/// An MCP tool definition with JSON Schema input.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Returns the full list of desktop MCP tool definitions.
pub fn desktop_mcp_tools() -> Vec<McpToolDef> {
    vec![
        McpToolDef {
            name: "desktop_get_tree".into(),
            description: "Return the accessibility tree for the desktop or a specific application."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Target application name" },
                    "max_depth": { "type": "integer", "description": "Maximum tree depth (default: 10)" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_find_elements".into(),
            description: "Find accessibility elements matching role, name, or state filters."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Filter by accessibility role" },
                    "name": { "type": "string", "description": "Filter by name (substring match)" },
                    "state": { "type": "string", "description": "Filter by state (e.g. enabled, focused)" },
                    "app": { "type": "string", "description": "Target application name" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_get_element".into(),
            description: "Get details about a specific element by its path.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Element path (e.g., /app/frame/button[0])" }
                },
                "required": ["path"]
            }),
        },
        McpToolDef {
            name: "desktop_get_text".into(),
            description: "Get the text content of an element.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Element path" }
                },
                "required": ["path"]
            }),
        },
        McpToolDef {
            name: "desktop_do_action".into(),
            description:
                "Invoke an accessibility action on an element (click, activate, set_value).".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Element path" },
                    "action": { "type": "string", "description": "Action name (click, activate, set_value)" },
                    "value": { "type": "string", "description": "Optional value for set_value action" }
                },
                "required": ["path", "action"]
            }),
        },
        McpToolDef {
            name: "desktop_focus".into(),
            description: "Set keyboard focus to an element.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Element path" }
                },
                "required": ["path"]
            }),
        },
        McpToolDef {
            name: "desktop_type".into(),
            description: "Type text at the current keyboard focus.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Text to type" },
                    // Computer-Use M8.a (Phase D) — see TypingCadenceOpts
                    // in ah-domain-types/src/desktop_cadence.rs for the
                    // full schema. We document the wire shape inline so
                    // an MCP client can construct a valid request from
                    // the tool description alone, without re-deriving
                    // it from the spec.
                    "cadence": {
                        "type": "object",
                        "description": "Optional human-cadence options for typing rhythm.",
                        "properties": {
                            "preset": { "type": "string", "enum": ["thoughtful", "quick", "texting", "careful"] },
                            "target_wpm": { "type": "number", "description": "Target words per minute" },
                            "jitter": { "type": "number", "description": "Standard-deviation-as-fraction-of-target (0.0..1.0)" },
                            "typo_rate": { "type": "number", "description": "Per-keystroke typo probability" },
                            "punctuation_pause_ms": {
                                "type": "array",
                                "items": { "type": "integer" },
                                "minItems": 2,
                                "maxItems": 2,
                                "description": "[min_ms, max_ms] extra pause after punctuation"
                            },
                            "inter_word_pause_ms": {
                                "type": "array",
                                "items": { "type": "integer" },
                                "minItems": 2,
                                "maxItems": 2,
                                "description": "[min_ms, max_ms] extra pause between words"
                            },
                            "backend": {
                                "type": "string",
                                "enum": ["strict", "best_effort"],
                                "description": "Backend-strictness hint (default: best_effort)"
                            }
                        }
                    }
                },
                "required": ["text"]
            }),
        },
        McpToolDef {
            name: "desktop_key".into(),
            description: "Press a key combination (e.g., ctrl+s, Return, alt+F4).".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "description": "Key combination" }
                },
                "required": ["key"]
            }),
        },
        McpToolDef {
            name: "desktop_click".into(),
            description: "Click at screen coordinates.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "x": { "type": "number", "description": "X coordinate" },
                    "y": { "type": "number", "description": "Y coordinate" },
                    "button": { "type": "string", "description": "Mouse button (left, right, middle, double)" },
                    "modifiers": { "type": "string", "description": "Modifier keys (e.g., ctrl+shift)" },
                    // Computer-Use M8.a (Phase D) — see MouseMotionOpts.
                    "motion": MOUSE_MOTION_SCHEMA.clone()
                },
                "required": ["x", "y"]
            }),
        },
        McpToolDef {
            name: "desktop_scroll".into(),
            description: "Scroll at screen coordinates.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "x": { "type": "number", "description": "X coordinate for scroll origin" },
                    "y": { "type": "number", "description": "Y coordinate for scroll origin" },
                    "direction": { "type": "string", "description": "Scroll direction (up, down, left, right)" },
                    "amount": { "type": "integer", "description": "Scroll amount in pixels (default: 120)" }
                },
                "required": ["direction", "amount"]
            }),
        },
        McpToolDef {
            name: "desktop_drag".into(),
            description: "Drag from one coordinate to another.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "from": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 2,
                        "maxItems": 2,
                        "description": "Start coordinates [x, y]"
                    },
                    "to": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 2,
                        "maxItems": 2,
                        "description": "End coordinates [x, y]"
                    },
                    // Computer-Use M8.a (Phase D).
                    "motion": MOUSE_MOTION_SCHEMA.clone()
                },
                "required": ["from", "to"]
            }),
        },
        McpToolDef {
            name: "desktop_run_script".into(),
            description: "Execute a JS/TS desktop automation script with the desktop API.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "script": { "type": "string", "description": "Script source code" }
                },
                "required": ["script"]
            }),
        },
        McpToolDef {
            name: "desktop_launch".into(),
            description:
                "Launch an application and wait for it to appear in the accessibility tree.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Command to execute" },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional command arguments"
                    }
                },
                "required": ["command"]
            }),
        },
        McpToolDef {
            name: "desktop_list_apps".into(),
            description: "List running applications with their accessibility status.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {}
            }),
        },
        McpToolDef {
            name: "desktop_wait".into(),
            description:
                "Wait for a condition to be met in the accessibility tree (polls until match)."
                    .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "condition": { "type": "string", "description": "Condition string (e.g., role:button,name:Save)" },
                    "timeout": { "type": "integer", "description": "Timeout in seconds (default: 10)" }
                },
                "required": ["condition"]
            }),
        },
        McpToolDef {
            name: "desktop_screenshot".into(),
            description: "Take a screenshot of the desktop or a specific application.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Target application name" },
                    "region": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 4,
                        "maxItems": 4,
                        "description": "Region [x, y, width, height]"
                    }
                }
            }),
        },
        McpToolDef {
            name: "desktop_ocr".into(),
            description: "Run OCR on the screen or a region (placeholder).".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "region": {
                        "type": "array",
                        "items": { "type": "number" },
                        "minItems": 4,
                        "maxItems": 4,
                        "description": "Region [x, y, width, height]"
                    },
                    "app": { "type": "string", "description": "Target application name" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_record".into(),
            description: "Record the desktop for a fixed duration.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "duration": { "type": "number", "description": "Recording duration in seconds" },
                    "output": { "type": "string", "description": "Output file path" }
                },
                "required": ["duration"]
            }),
        },
        McpToolDef {
            name: "desktop_remote_view_start".into(),
            description:
                "Start a request-scoped remote-view session (RustDesk host) for a LoginRequest."
                    .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "request_id": { "type": "string", "description": "Owning LoginRequest id (the surface is registered request-scoped, never globally reachable)" },
                    "server": { "type": "string", "description": "Relay server endpoint" },
                    "host_id": { "type": "string", "description": "Host ID for the session" },
                    "access_token": { "type": "string", "description": "Access token for viewers" },
                    "web_client_url": { "type": "string", "description": "Web client URL" }
                },
                "required": ["request_id"]
            }),
        },
        McpToolDef {
            name: "desktop_remote_view_stop".into(),
            description: "Stop the request-scoped remote-view session for a LoginRequest.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "request_id": { "type": "string", "description": "Owning LoginRequest id of the session to stop" }
                },
                "required": ["request_id"]
            }),
        },
        McpToolDef {
            name: "desktop_remote_view_status".into(),
            description: "Query the request-scoped remote-view session status for a LoginRequest."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "request_id": { "type": "string", "description": "Owning LoginRequest id of the session to query" }
                },
                "required": ["request_id"]
            }),
        },
        // -- Screen reader tools (M2.g1/g2/g3) --
        McpToolDef {
            name: "desktop_sr_start".into(),
            description: "Start speech capture (launch Orca with custom output module).".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "socket": { "type": "string", "description": "Unix socket path for NDJSON output" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_sr_stop".into(),
            description: "Stop speech capture.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "socket": { "type": "string", "description": "Unix socket path" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_sr_get_speech".into(),
            description: "Get all captured speech events, optionally filtered by kind.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "description": "Filter by event kind (navigation, announcement, alert, read_all, label, state)" },
                    "socket": { "type": "string", "description": "Unix socket path" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_sr_last_utterance".into(),
            description: "Get the most recent speech utterance.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "socket": { "type": "string", "description": "Unix socket path" }
                }
            }),
        },
        McpToolDef {
            name: "desktop_sr_navigate".into(),
            description: "Send a navigation command to Orca (next, previous, read_all).".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "description": "Direction: next, previous, or read_all" },
                    "app": { "type": "string", "description": "Target application name" }
                },
                "required": ["direction"]
            }),
        },
        McpToolDef {
            name: "desktop_sr_speak_element".into(),
            description: "Speak a specific element via AT-SPI (focus and let Orca announce it)."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Element path (e.g., /app/frame/button[0])" },
                    "app": { "type": "string", "description": "Target application name" }
                },
                "required": ["path"]
            }),
        },
        McpToolDef {
            name: "desktop_sr_assert_speech".into(),
            description: "Assert that expected text was spoken (polls with timeout).".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "expected": { "type": "string", "description": "Expected text (substring match, case-insensitive)" },
                    "timeout": { "type": "integer", "description": "Timeout in seconds (default: 5)" },
                    "socket": { "type": "string", "description": "Unix socket path" }
                },
                "required": ["expected"]
            }),
        },
    ]
}

/// Convert MCP tool input JSON to a [`DesktopRequest`].
///
/// The `tool_name` is the MCP tool name (e.g., `"desktop_get_tree"`),
/// and `input` is the JSON object passed by the MCP client.
pub fn mcp_input_to_request(
    tool_name: &str,
    input: &serde_json::Value,
) -> Result<DesktopRequest, String> {
    match tool_name {
        "desktop_get_tree" => Ok(DesktopRequest::GetTree {
            app: input["app"].as_str().map(|s| s.to_string()),
            max_depth: input["max_depth"].as_u64().map(|n| n as u32),
        }),
        "desktop_find_elements" => Ok(DesktopRequest::FindElements {
            role: input["role"].as_str().map(|s| s.to_string()),
            name: input["name"].as_str().map(|s| s.to_string()),
            state: input["state"].as_str().map(|s| s.to_string()),
            app: input["app"].as_str().map(|s| s.to_string()),
        }),
        "desktop_get_element" => {
            let path = input["path"].as_str().ok_or("missing required field: path")?;
            Ok(DesktopRequest::GetElement {
                path: path.to_string(),
            })
        }
        "desktop_get_text" => {
            let path = input["path"].as_str().ok_or("missing required field: path")?;
            Ok(DesktopRequest::GetText {
                path: path.to_string(),
            })
        }
        "desktop_do_action" => {
            let path = input["path"].as_str().ok_or("missing required field: path")?;
            let action = input["action"].as_str().ok_or("missing required field: action")?;
            Ok(DesktopRequest::DoAction {
                path: path.to_string(),
                action: action.to_string(),
                value: input["value"].as_str().map(|s| s.to_string()),
            })
        }
        "desktop_focus" => {
            let path = input["path"].as_str().ok_or("missing required field: path")?;
            Ok(DesktopRequest::Focus {
                path: path.to_string(),
            })
        }
        "desktop_type" => {
            let text = input["text"].as_str().ok_or("missing required field: text")?;
            // Computer-Use M8.a (Phase D): optional human-cadence opts.
            // We round-trip through the canonical typed wire-shape so
            // that an invalid `cadence` value surfaces as an error
            // here, in the MCP boundary, rather than later in the
            // runtime — matching the existing pattern for the other
            // optional fields on this tool.
            let cadence = if input["cadence"].is_null() {
                None
            } else {
                Some(
                    serde_json::from_value(input["cadence"].clone())
                        .map_err(|e| format!("invalid cadence: {e}"))?,
                )
            };
            Ok(DesktopRequest::Type {
                text: text.to_string(),
                cadence,
            })
        }
        "desktop_key" => {
            let key = input["key"].as_str().ok_or("missing required field: key")?;
            Ok(DesktopRequest::Key {
                key: key.to_string(),
            })
        }
        "desktop_click" => {
            let x = input["x"].as_f64().ok_or("missing required field: x")?;
            let y = input["y"].as_f64().ok_or("missing required field: y")?;
            // Computer-Use M8.a (Phase D): optional bezier-curve motion.
            let motion = if input["motion"].is_null() {
                None
            } else {
                Some(
                    serde_json::from_value(input["motion"].clone())
                        .map_err(|e| format!("invalid motion: {e}"))?,
                )
            };
            Ok(DesktopRequest::Click {
                x,
                y,
                button: input["button"].as_str().map(|s| s.to_string()),
                modifiers: input["modifiers"].as_str().map(|s| s.to_string()),
                motion,
            })
        }
        "desktop_scroll" => {
            let direction =
                input["direction"].as_str().ok_or("missing required field: direction")?;
            let amount = input["amount"].as_u64().ok_or("missing required field: amount")? as u32;
            Ok(DesktopRequest::Scroll {
                x: input["x"].as_f64(),
                y: input["y"].as_f64(),
                direction: direction.to_string(),
                amount,
            })
        }
        "desktop_drag" => {
            let from = input["from"].as_array().ok_or("missing required field: from")?;
            let to = input["to"].as_array().ok_or("missing required field: to")?;
            if from.len() != 2 || to.len() != 2 {
                return Err("from and to must each have exactly 2 elements".into());
            }
            // Computer-Use M8.a (Phase D): optional bezier-curve motion.
            let motion = if input["motion"].is_null() {
                None
            } else {
                Some(
                    serde_json::from_value(input["motion"].clone())
                        .map_err(|e| format!("invalid motion: {e}"))?,
                )
            };
            Ok(DesktopRequest::Drag {
                from: [
                    from[0].as_f64().ok_or("from[0] must be a number")?,
                    from[1].as_f64().ok_or("from[1] must be a number")?,
                ],
                to: [
                    to[0].as_f64().ok_or("to[0] must be a number")?,
                    to[1].as_f64().ok_or("to[1] must be a number")?,
                ],
                motion,
            })
        }
        "desktop_run_script" => {
            let script = input["script"].as_str().ok_or("missing required field: script")?;
            Ok(DesktopRequest::RunScript {
                script: script.to_string(),
            })
        }
        "desktop_launch" => {
            let program = input["command"].as_str().ok_or("missing required field: command")?;
            let args = input["args"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect());
            Ok(DesktopRequest::Launch {
                program: program.to_string(),
                args,
            })
        }
        "desktop_list_apps" => Ok(DesktopRequest::ListApps),
        "desktop_wait" => {
            let condition =
                input["condition"].as_str().ok_or("missing required field: condition")?;
            Ok(DesktopRequest::Wait {
                condition: condition.to_string(),
                timeout: input["timeout"].as_u64(),
            })
        }
        "desktop_screenshot" => Ok(DesktopRequest::Screenshot {
            app: input["app"].as_str().map(|s| s.to_string()),
            region: input["region"].as_array().and_then(|arr| {
                if arr.len() == 4 {
                    Some([
                        arr[0].as_f64()?,
                        arr[1].as_f64()?,
                        arr[2].as_f64()?,
                        arr[3].as_f64()?,
                    ])
                } else {
                    None
                }
            }),
        }),
        "desktop_ocr" => Ok(DesktopRequest::Ocr {
            region: input["region"].as_array().and_then(|arr| {
                if arr.len() == 4 {
                    Some([
                        arr[0].as_f64()?,
                        arr[1].as_f64()?,
                        arr[2].as_f64()?,
                        arr[3].as_f64()?,
                    ])
                } else {
                    None
                }
            }),
            app: input["app"].as_str().map(|s| s.to_string()),
        }),
        "desktop_sr_start" => Ok(DesktopRequest::SrStart {
            socket: input["socket"].as_str().map(|s| s.to_string()),
        }),
        "desktop_sr_stop" => Ok(DesktopRequest::SrStop {
            socket: input["socket"].as_str().map(|s| s.to_string()),
        }),
        "desktop_sr_get_speech" => Ok(DesktopRequest::SrGetSpeech {
            kind: input["kind"].as_str().map(|s| s.to_string()),
            socket: input["socket"].as_str().map(|s| s.to_string()),
        }),
        "desktop_sr_last_utterance" => Ok(DesktopRequest::SrLastUtterance {
            socket: input["socket"].as_str().map(|s| s.to_string()),
        }),
        "desktop_sr_navigate" => {
            let direction =
                input["direction"].as_str().ok_or("missing required field: direction")?;
            Ok(DesktopRequest::SrNavigate {
                direction: direction.to_string(),
                app: input["app"].as_str().map(|s| s.to_string()),
            })
        }
        "desktop_sr_speak_element" => {
            let path = input["path"].as_str().ok_or("missing required field: path")?;
            Ok(DesktopRequest::SrSpeakElement {
                path: path.to_string(),
                app: input["app"].as_str().map(|s| s.to_string()),
            })
        }
        "desktop_sr_assert_speech" => {
            let expected = input["expected"].as_str().ok_or("missing required field: expected")?;
            Ok(DesktopRequest::SrAssertSpeech {
                expected: expected.to_string(),
                timeout: input["timeout"].as_u64(),
                socket: input["socket"].as_str().map(|s| s.to_string()),
            })
        }
        _ => Err(format!("unknown desktop MCP tool: {}", tool_name)),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_spec_tools_have_definitions() {
        let tools = desktop_mcp_tools();
        let expected = [
            "desktop_get_tree",
            "desktop_find_elements",
            "desktop_get_element",
            "desktop_do_action",
            "desktop_get_text",
            "desktop_focus",
            "desktop_type",
            "desktop_key",
            "desktop_click",
            "desktop_scroll",
            "desktop_drag",
            "desktop_run_script",
            "desktop_screenshot",
            "desktop_ocr",
            "desktop_launch",
            "desktop_list_apps",
            "desktop_wait",
            "desktop_record",
            "desktop_remote_view_start",
            "desktop_remote_view_stop",
            "desktop_remote_view_status",
            "desktop_sr_start",
            "desktop_sr_stop",
            "desktop_sr_get_speech",
            "desktop_sr_last_utterance",
            "desktop_sr_navigate",
            "desktop_sr_speak_element",
            "desktop_sr_assert_speech",
        ];

        let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();

        for name in &expected {
            assert!(
                tool_names.contains(name),
                "missing MCP tool definition: {}",
                name
            );
        }

        assert_eq!(
            tools.len(),
            expected.len(),
            "tool count mismatch: expected {}, got {}",
            expected.len(),
            tools.len()
        );
    }

    #[test]
    fn test_tool_definitions_have_valid_schemas() {
        let tools = desktop_mcp_tools();
        for tool in &tools {
            assert!(!tool.name.is_empty(), "tool name must not be empty");
            assert!(
                !tool.description.is_empty(),
                "description must not be empty for {}",
                tool.name
            );
            assert!(
                tool.input_schema.is_object(),
                "input_schema must be an object for {}",
                tool.name
            );
            assert_eq!(
                tool.input_schema["type"], "object",
                "input_schema type must be 'object' for {}",
                tool.name
            );
        }
    }

    #[test]
    fn test_mcp_input_to_request_get_tree() {
        let input = serde_json::json!({"app": "Firefox", "max_depth": 5});
        let req = mcp_input_to_request("desktop_get_tree", &input).unwrap();
        assert_eq!(
            req,
            DesktopRequest::GetTree {
                app: Some("Firefox".into()),
                max_depth: Some(5),
            }
        );
    }

    #[test]
    fn test_mcp_input_to_request_click() {
        let input = serde_json::json!({"x": 100, "y": 200, "button": "right"});
        let req = mcp_input_to_request("desktop_click", &input).unwrap();
        assert_eq!(
            req,
            DesktopRequest::Click {
                x: 100.0,
                y: 200.0,
                button: Some("right".into()),
                modifiers: None,
                motion: None,
            }
        );
    }

    #[test]
    fn test_mcp_input_to_request_missing_required() {
        let input = serde_json::json!({});
        assert!(mcp_input_to_request("desktop_get_element", &input).is_err());
        assert!(mcp_input_to_request("desktop_click", &input).is_err());
        assert!(mcp_input_to_request("desktop_type", &input).is_err());
    }

    #[test]
    fn test_mcp_input_to_request_unknown_tool() {
        let input = serde_json::json!({});
        assert!(mcp_input_to_request("unknown_tool", &input).is_err());
    }

    #[test]
    fn test_mcp_input_to_request_list_apps() {
        let input = serde_json::json!({});
        let req = mcp_input_to_request("desktop_list_apps", &input).unwrap();
        assert!(matches!(req, DesktopRequest::ListApps));
    }

    #[test]
    fn test_mcp_input_to_request_launch() {
        let input = serde_json::json!({"command": "firefox", "args": ["--new-window"]});
        let req = mcp_input_to_request("desktop_launch", &input).unwrap();
        assert_eq!(
            req,
            DesktopRequest::Launch {
                program: "firefox".into(),
                args: Some(vec!["--new-window".into()]),
            }
        );
    }

    #[test]
    fn test_mcp_input_to_request_drag() {
        let input = serde_json::json!({"from": [10, 20], "to": [300, 400]});
        let req = mcp_input_to_request("desktop_drag", &input).unwrap();
        assert_eq!(
            req,
            DesktopRequest::Drag {
                from: [10.0, 20.0],
                to: [300.0, 400.0],
                motion: None,
            }
        );
    }

    /// Roundtrip: for each tool definition, build a sample MCP input,
    /// convert to DesktopRequest, and verify the tool name matches.
    #[test]
    fn test_mcp_roundtrip_tool_names() {
        let tools = desktop_mcp_tools();
        let sample_inputs: Vec<(&str, serde_json::Value)> = vec![
            ("desktop_get_tree", serde_json::json!({})),
            ("desktop_find_elements", serde_json::json!({})),
            ("desktop_get_element", serde_json::json!({"path": "/app"})),
            ("desktop_get_text", serde_json::json!({"path": "/app"})),
            (
                "desktop_do_action",
                serde_json::json!({"path": "/app", "action": "click"}),
            ),
            ("desktop_focus", serde_json::json!({"path": "/app"})),
            ("desktop_type", serde_json::json!({"text": "hi"})),
            ("desktop_key", serde_json::json!({"key": "Return"})),
            ("desktop_click", serde_json::json!({"x": 0, "y": 0})),
            (
                "desktop_scroll",
                serde_json::json!({"direction": "down", "amount": 120}),
            ),
            (
                "desktop_drag",
                serde_json::json!({"from": [0, 0], "to": [1, 1]}),
            ),
            ("desktop_run_script", serde_json::json!({"script": "1+1"})),
            ("desktop_launch", serde_json::json!({"command": "echo"})),
            ("desktop_list_apps", serde_json::json!({})),
            (
                "desktop_wait",
                serde_json::json!({"condition": "role:button"}),
            ),
            ("desktop_screenshot", serde_json::json!({})),
            ("desktop_ocr", serde_json::json!({})),
        ];

        for (tool_name, input) in &sample_inputs {
            // Verify tool definition exists.
            assert!(
                tools.iter().any(|t| t.name == *tool_name),
                "no tool definition for {}",
                tool_name
            );

            // Convert and verify tool name matches.
            let req = mcp_input_to_request(tool_name, input)
                .unwrap_or_else(|e| panic!("conversion failed for {}: {}", tool_name, e));
            assert_eq!(
                req.mcp_tool_name(),
                *tool_name,
                "tool name mismatch for {}",
                tool_name
            );
        }
    }

    // -----------------------------------------------------------------
    // Computer-Use M8.a (Phase D) — MCP-side parsing of cadence/motion.
    // -----------------------------------------------------------------

    #[test]
    fn test_mcp_input_to_request_type_with_cadence() {
        use ah_domain_types::desktop_cadence::{TypingBackend, TypingPreset};

        let input = serde_json::json!({
            "text": "hi",
            "cadence": {
                "preset": "texting",
                "target_wpm": 50.0,
                "backend": "best_effort",
            },
        });
        let req = mcp_input_to_request("desktop_type", &input).unwrap();
        match req {
            DesktopRequest::Type {
                text,
                cadence: Some(c),
            } => {
                assert_eq!(text, "hi");
                assert_eq!(c.preset, Some(TypingPreset::Texting));
                assert_eq!(c.target_wpm, Some(50.0));
                assert_eq!(c.backend, Some(TypingBackend::BestEffort));
            }
            other => panic!("expected Type with cadence, got {other:?}"),
        }
    }

    #[test]
    fn test_mcp_input_to_request_type_without_cadence_stays_none() {
        // Backward compatibility: a `desktop_type` call without the
        // `cadence` field must continue to work and produce
        // `cadence: None` so the runtime takes the fast-path.
        let input = serde_json::json!({"text": "hi"});
        let req = mcp_input_to_request("desktop_type", &input).unwrap();
        match req {
            DesktopRequest::Type { cadence, .. } => assert!(cadence.is_none()),
            other => panic!("expected Type, got {other:?}"),
        }
    }

    #[test]
    fn test_mcp_input_to_request_type_invalid_cadence_errors() {
        // Garbage in the cadence field must produce an error, not a
        // silent fallback — the spec is explicit that the cadence
        // schema is structured.
        let input = serde_json::json!({"text": "hi", "cadence": "garbage"});
        let res = mcp_input_to_request("desktop_type", &input);
        assert!(res.is_err(), "expected error, got {res:?}");
    }

    #[test]
    fn test_mcp_input_to_request_click_with_motion() {
        use ah_domain_types::desktop_cadence::MousePreset;

        let input = serde_json::json!({
            "x": 100.0,
            "y": 200.0,
            "motion": {
                "preset": "careful",
                "overshoot_rate": 0.15,
            },
        });
        let req = mcp_input_to_request("desktop_click", &input).unwrap();
        match req {
            DesktopRequest::Click {
                motion: Some(m), ..
            } => {
                assert_eq!(m.preset, Some(MousePreset::Careful));
                assert_eq!(m.overshoot_rate, Some(0.15));
            }
            other => panic!("expected Click with motion, got {other:?}"),
        }
    }

    #[test]
    fn test_mcp_input_to_request_drag_with_motion() {
        use ah_domain_types::desktop_cadence::MouseCurve;

        let input = serde_json::json!({
            "from": [0, 0],
            "to": [200, 100],
            "motion": {
                "curve": "linear",
                "duration_ms": [100, 200],
            },
        });
        let req = mcp_input_to_request("desktop_drag", &input).unwrap();
        match req {
            DesktopRequest::Drag {
                motion: Some(m), ..
            } => {
                assert_eq!(m.curve, Some(MouseCurve::Linear));
                assert_eq!(m.duration_ms, Some((100, 200)));
            }
            other => panic!("expected Drag with motion, got {other:?}"),
        }
    }

    #[test]
    fn test_mcp_input_to_request_click_invalid_motion_errors() {
        let input = serde_json::json!({"x": 0, "y": 0, "motion": "garbage"});
        let res = mcp_input_to_request("desktop_click", &input);
        assert!(res.is_err(), "expected error, got {res:?}");
    }
}
