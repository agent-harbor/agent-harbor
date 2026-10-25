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
            name: "desktop_windows".into(),
            description: "List top-level windows with their title, AXDocument, focus state and \
                          bounds (macOS)."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Restrict the listing to one application" },
                    "focused": { "type": "boolean", "description": "Only list the focused window" },
                    "workspace": { "type": "string", "description": "Only list windows whose document or title contains this path" }
                }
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
        // -- Session-scoped remote view (M2.e) --
        //
        // The *global* remote-view MCP tools were removed with the globally
        // reachable ad-hoc remote-view session (Interactive-Login-Requests M6):
        // a login surface is created, scoped, authorized and torn down through a
        // durable `LoginRequest`, never through a global session an MCP tool
        // could start. These three are not that shape and must never become it.
        //
        // Every one of them declares `session` as **required**, so there is no
        // call an MCP client can make that reaches a surface without naming
        // whose it is — the guarantee
        // `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current
        // Bugs" #3 states. The CLI verb can afford an optional `--session`
        // because it falls back to `AH_DESKTOP_SESSION` and then refuses; an MCP
        // client has no such environment speaking for it, and defaulting to the
        // *server's* `--session` would be an ambient "the" surface by another
        // name. The schema half of that property is asserted here, the mapping
        // half in `mcp_input_to_request`'s `remote_view_session` helper, and
        // both are re-asserted from outside Rust by the two macOS shell suites.
        McpToolDef {
            name: "desktop_remote_view_start".into(),
            description: "Start a remote-view host for one desktop session (RustDesk, or wayvnc \
                          on Linux). The session that will own the surface must be named."
                .into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Desktop session id or name that will own the surface" },
                    "provider": {
                        "type": "string",
                        "enum": ["rustdesk", "wayvnc"],
                        "description": "Remote-view provider to launch (default: rustdesk)"
                    },
                    "server_endpoint": { "type": "string", "description": "Relay/signalling endpoint (RustDesk hbbs/hbbr), or the host:port wayvnc binds to" },
                    "access_token": { "type": "string", "description": "Access password/token for the host" },
                    "web_client_url": { "type": "string", "description": "Browser client URL to record on the surface entry" }
                },
                "required": ["session", "server_endpoint"]
            }),
        },
        McpToolDef {
            name: "desktop_remote_view_stop".into(),
            description: "Stop the remote-view host owned by one desktop session.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Desktop session id or name whose surface is stopped" }
                },
                "required": ["session"]
            }),
        },
        McpToolDef {
            name: "desktop_remote_view_status".into(),
            description: "Report the remote-view surface owned by one desktop session.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Desktop session id or name to report" }
                },
                "required": ["session"]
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

// ---------------------------------------------------------------------------
// The one tool whose request is not in the shared vocabulary
// ---------------------------------------------------------------------------

/// `desktop_windows`' arguments — the same three filters `ah desktop windows`
/// takes, forwarded verbatim.
///
/// # Why this is not a `DesktopRequest` variant
///
/// [`DesktopRequest`] is the *cross-platform* vocabulary: every variant in it
/// is a verb both the Linux and the macOS substrates implement, which is what
/// makes "the CLI and the MCP server accept the same parameters" a contract
/// rather than a coincidence. `ah desktop windows` has no Linux implementation
/// at all — its own `bail!` sends a Linux caller to
/// `ah desktop find --role frame` — and the payload it returns
/// ([`super::macos_substrate::WindowInfo`]) is deliberately macOS-local so that
/// it can carry `deny_unknown_fields` at the M3.c dispatch boundary, which a
/// shared type could not.
///
/// Promoting a `Windows` variant into `ah-domain-types` to reach the MCP server
/// would therefore claim a cross-platform contract nothing on Linux produces —
/// the exact decision M3.c already took for these two listings and the M3.c
/// listings suite already asserts. So the macOS-local verb gets a macOS-local
/// request, and [`DesktopToolRequest`] is the seam that lets the MCP server
/// carry both kinds without the shared enum growing a platform-specific arm.
///
/// The three remote-view variants added for M2.e are the contrasting case, and
/// the contrast is the test rather than the mood: `RemoteViewProvider` already
/// has a Linux arm (`Wayvnc`) behind the same provider-neutral trait, so a
/// remote-view request *is* something both substrates answer. Being in the
/// shared enum is a claim about implementations, and that claim is true there
/// and false here.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "command", rename = "windows", rename_all = "camelCase")]
pub struct WindowsToolRequest {
    /// Restrict the listing to one application (`--app`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Only list the focused window (`--focused`).
    pub focused: bool,
    /// Only list windows whose document or title contains this path
    /// (`--workspace`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// Everything an MCP `tools/call` can ask for: the shared vocabulary, plus the
/// macOS-local verbs that have no place in it.
///
/// `untagged` because each arm already serializes with its own `command` tag,
/// so the describe-only fallback in [`super::mcp_server`] prints the same shape
/// it always did.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(untagged)]
pub enum DesktopToolRequest {
    /// A verb in the shared cross-platform vocabulary.
    Shared(DesktopRequest),
    /// `desktop_windows`. See [`WindowsToolRequest`] for why it is not in it.
    Windows(WindowsToolRequest),
}

/// Convert MCP tool input JSON to a [`DesktopToolRequest`].
///
/// This is the mapping the MCP server uses. It delegates to
/// [`mcp_input_to_request`] for every tool in the shared vocabulary, so a tool
/// that belongs there cannot be handled here by accident, and an unknown tool
/// is still an error rather than a silently empty request.
pub fn mcp_input_to_tool_request(
    tool_name: &str,
    input: &serde_json::Value,
) -> Result<DesktopToolRequest, String> {
    if tool_name == "desktop_windows" {
        return Ok(DesktopToolRequest::Windows(WindowsToolRequest {
            app: input["app"].as_str().map(|s| s.to_string()),
            focused: input["focused"].as_bool().unwrap_or(false),
            workspace: input["workspace"].as_str().map(|s| s.to_string()),
        }));
    }

    mcp_input_to_request(tool_name, input).map(DesktopToolRequest::Shared)
}

/// Convert MCP tool input JSON to a [`DesktopRequest`].
///
/// The `tool_name` is the MCP tool name (e.g., `"desktop_get_tree"`),
/// and `input` is the JSON object passed by the MCP client. Tools outside the
/// shared vocabulary are rejected here and handled by
/// [`mcp_input_to_tool_request`].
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
        "desktop_remote_view_start" => {
            let server_endpoint = input["server_endpoint"]
                .as_str()
                .ok_or("missing required field: server_endpoint")?;
            // Round-tripped through the canonical enum rather than matched on
            // strings here, so an unknown provider is an error at the MCP
            // boundary and the accepted tokens cannot drift from the ones
            // `RemoteViewProvider` serializes.
            let provider = if input["provider"].is_null() {
                None
            } else {
                Some(
                    serde_json::from_value(input["provider"].clone())
                        .map_err(|e| format!("invalid provider: {e}"))?,
                )
            };
            Ok(DesktopRequest::RemoteViewStart {
                session: remote_view_session(input)?,
                provider,
                server_endpoint: server_endpoint.to_string(),
                access_token: input["access_token"].as_str().map(|s| s.to_string()),
                web_client_url: input["web_client_url"].as_str().map(|s| s.to_string()),
            })
        }
        "desktop_remote_view_stop" => Ok(DesktopRequest::RemoteViewStop {
            session: remote_view_session(input)?,
        }),
        "desktop_remote_view_status" => Ok(DesktopRequest::RemoteViewStatus {
            session: remote_view_session(input)?,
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

/// The owning desktop session for a remote-view tool call.
///
/// This is the mapping half of the "no ambient surface" guarantee
/// (`specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
/// #3). `DesktopRequest`'s `session` field is a plain `String`, so the *type*
/// already refuses a request that carries no key; this function is what refuses
/// a key that is present and empty.
///
/// Blank is refused rather than passed on, and that is not pedantry about
/// whitespace. `session_remote_view::resolve_session_key` treats an empty
/// `--session` as *absent* and falls back to `AH_DESKTOP_SESSION`, so handing it
/// `""` would silently aim the call at whatever session the server process
/// happens to have in its environment — an ambient "the" surface reached by a
/// caller who never named one. There is exactly one place that can happen and
/// this is it.
fn remote_view_session(input: &serde_json::Value) -> Result<String, String> {
    match input["session"].as_str().map(str::trim) {
        Some(session) if !session.is_empty() => Ok(session.to_string()),
        _ => Err(
            "missing required field: session. The remote-view surface is scoped to a \
                  desktop session and is never global; name the session to act on."
                .to_string(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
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
            "desktop_windows",
            "desktop_wait",
            "desktop_record",
            "desktop_sr_start",
            "desktop_sr_stop",
            "desktop_sr_get_speech",
            "desktop_sr_last_utterance",
            "desktop_sr_navigate",
            "desktop_sr_speak_element",
            "desktop_sr_assert_speech",
            "desktop_remote_view_start",
            "desktop_remote_view_stop",
            "desktop_remote_view_status",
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_mcp_input_to_request_missing_required() {
        let input = serde_json::json!({});
        assert!(mcp_input_to_request("desktop_get_element", &input).is_err());
        assert!(mcp_input_to_request("desktop_click", &input).is_err());
        assert!(mcp_input_to_request("desktop_type", &input).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_mcp_input_to_request_unknown_tool() {
        let input = serde_json::json!({});
        assert!(mcp_input_to_request("unknown_tool", &input).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_mcp_input_to_request_list_apps() {
        let input = serde_json::json!({});
        let req = mcp_input_to_request("desktop_list_apps", &input).unwrap();
        assert!(matches!(req, DesktopRequest::ListApps));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // -----------------------------------------------------------------
    // Computer-Use M3.c — `desktop_windows`, the macOS-local tool.
    // -----------------------------------------------------------------

    /// The tool has to be *declared*, or an MCP client never learns it exists
    /// however well the execution path works — and it has to declare all three
    /// filters, or a client can only ask for the unfiltered listing.
    #[test]
    #[serial_test::parallel(env)]
    fn desktop_windows_is_declared_with_every_cli_filter() {
        let tool = desktop_mcp_tools()
            .into_iter()
            .find(|t| t.name == "desktop_windows")
            .expect("desktop_windows must appear in tools/list");

        let properties = tool.input_schema["properties"]
            .as_object()
            .expect("desktop_windows must declare an object schema");
        for filter in ["app", "focused", "workspace"] {
            assert!(
                properties.contains_key(filter),
                "desktop_windows drops the CLI's --{filter} filter: {properties:?}"
            );
        }
        // Nothing may be required: `ah desktop windows` with no filters is the
        // whole listing, and the tool must be callable the same way.
        assert!(
            tool.input_schema.get("required").is_none(),
            "desktop_windows must be callable with no arguments, like the CLI verb"
        );
    }

    /// The filters must survive the mapping, not only the declaration. A schema
    /// that advertises `--workspace` while the mapping drops it is worse than
    /// not offering it: the client's filter silently does nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn desktop_windows_forwards_every_cli_filter() {
        let input = serde_json::json!({
            "app": "Fixture",
            "focused": true,
            "workspace": "/Users/agent/work/branch"
        });
        let req = mcp_input_to_tool_request("desktop_windows", &input).unwrap();
        assert_eq!(
            req,
            DesktopToolRequest::Windows(WindowsToolRequest {
                app: Some("Fixture".into()),
                focused: true,
                workspace: Some("/Users/agent/work/branch".into()),
            })
        );
    }

    /// The unfiltered call is the common one, and `focused` must default to
    /// *false* rather than to "whatever `as_bool` did with a missing key".
    #[test]
    #[serial_test::parallel(env)]
    fn desktop_windows_defaults_to_the_unfiltered_listing() {
        let req = mcp_input_to_tool_request("desktop_windows", &serde_json::json!({})).unwrap();
        assert_eq!(
            req,
            DesktopToolRequest::Windows(WindowsToolRequest {
                app: None,
                focused: false,
                workspace: None,
            })
        );
    }

    /// The seam must not become a catch-all. `mcp_input_to_tool_request`
    /// delegates everything it does not own, so an unknown tool still has to be
    /// an error — otherwise a typo'd tool name would arrive at the executor as
    /// some plausible request.
    #[test]
    #[serial_test::parallel(env)]
    fn the_tool_request_seam_still_rejects_an_unknown_tool() {
        let err = mcp_input_to_tool_request("desktop_teleport", &serde_json::json!({}))
            .expect_err("an unknown tool must not map to a request");
        assert!(
            err.contains("desktop_teleport"),
            "the error must name the tool it rejected, got {err}"
        );
    }

    /// Everything in the shared vocabulary must still go through
    /// [`mcp_input_to_request`] unchanged, so the seam adds a tool rather than
    /// forking the mapping.
    #[test]
    #[serial_test::parallel(env)]
    fn the_tool_request_seam_delegates_the_shared_vocabulary() {
        let input = serde_json::json!({"app": "firefox", "max_depth": 3});
        assert_eq!(
            mcp_input_to_tool_request("desktop_get_tree", &input).unwrap(),
            DesktopToolRequest::Shared(mcp_input_to_request("desktop_get_tree", &input).unwrap()),
        );
    }

    /// The describe-only fallback prints the request it parsed, so
    /// `desktop_windows` has to serialize with the same `command`-tagged shape
    /// every other request has — an untagged blob would read as a different
    /// kind of object in the one place both appear.
    #[test]
    #[serial_test::parallel(env)]
    fn the_windows_request_serializes_with_a_command_tag() {
        let req = mcp_input_to_tool_request(
            "desktop_windows",
            &serde_json::json!({"app": "Fixture", "focused": true}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&req).unwrap(),
            serde_json::json!({"command": "windows", "app": "Fixture", "focused": true})
        );
    }

    /// Roundtrip: for each tool definition, build a sample MCP input,
    /// convert to DesktopRequest, and verify the tool name matches.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_mcp_input_to_request_type_invalid_cadence_errors() {
        // Garbage in the cadence field must produce an error, not a
        // silent fallback — the spec is explicit that the cadence
        // schema is structured.
        let input = serde_json::json!({"text": "hi", "cadence": "garbage"});
        let res = mcp_input_to_request("desktop_type", &input);
        assert!(res.is_err(), "expected error, got {res:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_mcp_input_to_request_click_invalid_motion_errors() {
        let input = serde_json::json!({"x": 0, "y": 0, "motion": "garbage"});
        let res = mcp_input_to_request("desktop_click", &input);
        assert!(res.is_err(), "expected error, got {res:?}");
    }

    // -----------------------------------------------------------------
    // Computer-Use M2.e — the session-scoped remote-view tools.
    // -----------------------------------------------------------------

    /// The three tool names, collected from the definitions themselves rather
    /// than written down twice. Used by the property tests below so that a
    /// fourth remote-view tool is covered the day it is added, and so that
    /// *deleting* one cannot make a property pass vacuously.
    fn declared_remote_view_tools() -> Vec<McpToolDef> {
        desktop_mcp_tools()
            .into_iter()
            .filter(|t| t.name.starts_with("desktop_remote_view_"))
            .collect()
    }

    /// Every remote-view tool declares its session key as **required**.
    ///
    /// This is the schema half of the guarantee that no MCP call can reach a
    /// surface without naming whose it is — the thing that keeps these three
    /// from reinstating the global `/remote-view` that
    /// `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current
    /// Bugs" #3 removed. Asserted as a *property* over whatever remote-view
    /// tools exist, with the count checked first: a filter that matched nothing
    /// would otherwise satisfy "every one of them requires a session".
    #[test]
    #[serial_test::parallel(env)]
    fn every_remote_view_tool_requires_a_session() {
        let tools = declared_remote_view_tools();
        assert!(
            tools.len() >= 3,
            "expected at least the start/stop/status trio, found {} — the requirement \
             check below would pass vacuously",
            tools.len()
        );
        for name in [
            "desktop_remote_view_start",
            "desktop_remote_view_stop",
            "desktop_remote_view_status",
        ] {
            assert!(
                tools.iter().any(|t| t.name == name),
                "missing MCP tool definition: {name}"
            );
        }

        for tool in &tools {
            let properties = tool.input_schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{} must declare an object schema", tool.name));
            assert!(
                properties.contains_key("session"),
                "{} does not offer a session key at all: {properties:?}",
                tool.name
            );
            let required = tool.input_schema["required"]
                .as_array()
                .unwrap_or_else(|| panic!("{} must declare required fields", tool.name));
            assert!(
                required.iter().any(|f| f == "session"),
                "{} lets a client omit the session: an unowned surface is the retired \
                 global shape; required = {required:?}",
                tool.name
            );
        }
    }

    /// The mapping half of the same property. A schema that says "required"
    /// while the mapping defaults the value is worse than no schema at all: the
    /// client is told it must name a session and the server acts as if it had
    /// not.
    #[test]
    #[serial_test::parallel(env)]
    fn a_remote_view_call_without_a_session_is_refused() {
        // `start` is given every *other* required field, so what is being
        // measured is the missing session and not the missing endpoint.
        let cases: [(&str, serde_json::Value); 3] = [
            (
                "desktop_remote_view_start",
                serde_json::json!({"server_endpoint": "relay.example.com:21116"}),
            ),
            ("desktop_remote_view_stop", serde_json::json!({})),
            ("desktop_remote_view_status", serde_json::json!({})),
        ];
        for (tool, input) in cases {
            let err = mcp_input_to_tool_request(tool, &input)
                .expect_err("a remote-view call naming no session must be refused");
            assert!(
                err.contains("session"),
                "{tool}'s refusal must name the key it wanted, got {err}"
            );
        }
    }

    /// A *blank* session is refused too, and this is the sharper half of the
    /// check. `resolve_session_key` reads an empty `--session` as absent and
    /// falls back to `AH_DESKTOP_SESSION`, so a mapping that forwarded `""`
    /// would aim the call at whatever session the server's environment names —
    /// a defaulted surface reached by a caller who named none. Deleting the
    /// blank guard in `remote_view_session` leaves
    /// `a_remote_view_call_without_a_session_is_refused` green and turns this
    /// one red.
    #[test]
    #[serial_test::parallel(env)]
    fn a_blank_remote_view_session_is_refused_rather_than_defaulted() {
        for blank in ["", "   ", "\t\n"] {
            for tool in declared_remote_view_tools() {
                let input = serde_json::json!({
                    "session": blank,
                    // Present so that `start` fails on the session and not on a
                    // missing endpoint.
                    "server_endpoint": "relay.example.com:21116",
                });
                let result = mcp_input_to_tool_request(&tool.name, &input);
                let err = match result {
                    Err(err) => err,
                    Ok(request) => panic!(
                        "{} accepted the blank session {blank:?} and built {request:?}; \
                         `resolve_session_key` would then fall back to AH_DESKTOP_SESSION",
                        tool.name
                    ),
                };
                assert!(
                    err.contains("session"),
                    "{}'s refusal must name the key it wanted, got {err}",
                    tool.name
                );
            }
        }
    }

    /// Every flag `ah desktop session remote-view start` takes survives the
    /// mapping. A schema that advertises `--provider` while the mapping drops it
    /// silently starts RustDesk for a caller who asked for wayvnc.
    #[test]
    #[serial_test::parallel(env)]
    fn remote_view_start_forwards_every_cli_flag() {
        use ah_domain_types::remote_view::RemoteViewProvider;

        let input = serde_json::json!({
            "session": "d-abc",
            "provider": "wayvnc",
            "server_endpoint": "127.0.0.1:5900",
            "access_token": "hunter2",
            "web_client_url": "https://web.example.com/?id=x",
        });
        assert_eq!(
            mcp_input_to_tool_request("desktop_remote_view_start", &input).unwrap(),
            DesktopToolRequest::Shared(DesktopRequest::RemoteViewStart {
                session: "d-abc".into(),
                provider: Some(RemoteViewProvider::Wayvnc),
                server_endpoint: "127.0.0.1:5900".into(),
                access_token: Some("hunter2".into()),
                web_client_url: Some("https://web.example.com/?id=x".into()),
            })
        );
    }

    /// An unknown provider is an error at the boundary rather than a silent
    /// fallback to RustDesk — the same discipline the cadence/motion fields get.
    #[test]
    #[serial_test::parallel(env)]
    fn remote_view_start_refuses_an_unknown_provider() {
        let input = serde_json::json!({
            "session": "d-abc",
            "provider": "teamviewer",
            "server_endpoint": "relay:21116",
        });
        let err = mcp_input_to_request("desktop_remote_view_start", &input)
            .expect_err("an unknown provider must not silently become rustdesk");
        assert!(err.contains("provider"), "{err}");
    }

    /// The tool name each request reports is the tool that produced it, so the
    /// `mcp_exec` refusal arm names the verb rather than "this request".
    #[test]
    #[serial_test::parallel(env)]
    fn the_remote_view_requests_report_their_own_tool_names() {
        for tool in ["desktop_remote_view_stop", "desktop_remote_view_status"] {
            let req = mcp_input_to_request(tool, &serde_json::json!({"session": "d-1"})).unwrap();
            assert_eq!(req.mcp_tool_name(), tool);
        }
        let start = mcp_input_to_request(
            "desktop_remote_view_start",
            &serde_json::json!({"session": "d-1", "server_endpoint": "relay:21116"}),
        )
        .unwrap();
        assert_eq!(start.mcp_tool_name(), "desktop_remote_view_start");
    }
}
