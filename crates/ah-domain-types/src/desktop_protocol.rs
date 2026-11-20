// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop protocol types: request/response schemas, error payloads,
//! capability requirements, and the canonical read-node contract.
//!
//! These types define the wire format shared between CLI output,
//! MCP tool results, and internal automation services.
//!
//! ## Human-cadence options (Computer-Use M8.a, Phase D)
//!
//! The Tier 2 input tools — `desktop_type`, `desktop_click`, and
//! `desktop_drag` — accept optional human-cadence parameters that
//! produce realistic timing and motion. See the
//! [`crate::desktop_cadence`] module for the wire-shaped option
//! structs ([`crate::desktop_cadence::TypingCadenceOpts`] and
//! [`crate::desktop_cadence::MouseMotionOpts`]) and the
//! preset → sampler resolution they layer over. The fields land on
//! the relevant variants of [`crate::desktop_requests::DesktopRequest`]
//! (`Type::cadence`, `Click::motion`, `Drag::motion`) with
//! `#[serde(default, skip_serializing_if = "Option::is_none")]` so
//! pre-M8.a clients continue to round-trip unchanged.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 1. Canonical read-node contract (accessibility tree node)
// ---------------------------------------------------------------------------

/// A single node in the accessibility tree.
///
/// This is the canonical shape returned by `desktop_get_tree`,
/// `desktop_find_elements`, and `desktop_get_element` across all
/// supported operating systems.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityNode {
    /// Stable element path (e.g., "/app/frame/button[0]")
    pub path: String,
    /// Accessibility role (e.g., "push button", "text", "frame")
    pub role: String,
    /// Human-readable name/label
    pub name: String,
    /// Current states (e.g., ["enabled", "focusable", "focused"])
    pub states: Vec<String>,
    /// Current value (for sliders, text fields, etc.)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Text content (for text elements)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Bounding rectangle `[x, y, width, height]`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[f64; 4]>,
    /// Available accessibility actions
    pub actions: Vec<String>,
    /// Child nodes
    #[serde(default)]
    pub children: Vec<AccessibilityNode>,
}

// ---------------------------------------------------------------------------
// 2. Machine-readable error payload
// ---------------------------------------------------------------------------

/// Machine-readable error payload for desktop automation failures.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DesktopError {
    /// Session where the error occurred
    pub session_id: String,
    /// Source of the failure (e.g., "appium", "compositor", "at-spi", "rustdesk")
    pub source: String,
    /// Capability key that failed (e.g., "tree.read", "screenshot")
    pub capability: String,
    /// Stable machine-readable error code
    pub code: String,
    /// Human-readable error message
    pub message: String,
    /// Recovery hint for the caller
    pub recovery_hint: String,
}

// ---------------------------------------------------------------------------
// 3. CLI / MCP result payload
// ---------------------------------------------------------------------------

/// Result payload for CLI and MCP tool responses.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DesktopResult {
    /// Session this result belongs to
    pub session_id: String,
    /// The tool/command that produced this result
    pub command: String,
    /// Whether the operation succeeded
    pub success: bool,
    /// Result data (command-specific)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    /// Error info if success is false
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<DesktopError>,
}

// ---------------------------------------------------------------------------
// 4. Capability requirement declarations
// ---------------------------------------------------------------------------

/// Declaration of capabilities required by a command.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandCapabilityRequirement {
    /// Command name
    pub command: String,
    /// Required capability keys
    pub requires: Vec<String>,
}

/// Known capability feature keys.
pub mod capabilities {
    pub const TREE_READ: &str = "tree.read";
    pub const TREE_WRITE: &str = "tree.write";
    pub const SCRIPT: &str = "script";
    pub const SCREENSHOT: &str = "screenshot";
    pub const RECORDING: &str = "recording";
    pub const OCR: &str = "ocr";
    pub const SCREEN_READER: &str = "screen_reader";
    pub const REMOTE_VIEW: &str = "remote_view";
    pub const BROWSER_PROFILE_LOGIN: &str = "browser_profile_login";
}

/// Returns the capability requirements for all known desktop commands.
pub fn command_requirements() -> Vec<CommandCapabilityRequirement> {
    use capabilities::*;

    vec![
        CommandCapabilityRequirement {
            command: "desktop_get_tree".into(),
            requires: vec![TREE_READ.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_find_elements".into(),
            requires: vec![TREE_READ.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_get_element".into(),
            requires: vec![TREE_READ.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_get_text".into(),
            requires: vec![TREE_READ.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_click".into(),
            requires: vec![TREE_READ.into(), TREE_WRITE.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_type".into(),
            requires: vec![TREE_READ.into(), TREE_WRITE.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_screenshot".into(),
            requires: vec![SCREENSHOT.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_run_script".into(),
            requires: vec![SCRIPT.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_start_recording".into(),
            requires: vec![RECORDING.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_stop_recording".into(),
            requires: vec![RECORDING.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_ocr".into(),
            requires: vec![OCR.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_remote_view".into(),
            requires: vec![REMOTE_VIEW.into()],
        },
        CommandCapabilityRequirement {
            command: "desktop_browser_login".into(),
            requires: vec![BROWSER_PROFILE_LOGIN.into()],
        },
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // test_error_payload_schema_validates
    // -----------------------------------------------------------------------

    #[test]
    fn test_error_payload_schema_validates() {
        // Known failure modes with realistic payloads
        let failure_modes = vec![
            DesktopError {
                session_id: "sess-001".into(),
                source: "appium".into(),
                capability: "tree.read".into(),
                code: "APPIUM_CRASH".into(),
                message: "Appium server exited unexpectedly with code 137".into(),
                recovery_hint: "Restart the Appium server with `ah desktop doctor --fix`".into(),
            },
            DesktopError {
                session_id: "sess-002".into(),
                source: "at-spi".into(),
                capability: "tree.read".into(),
                code: "AT_SPI_UNAVAILABLE".into(),
                message: "AT-SPI D-Bus interface not found on session bus".into(),
                recovery_hint: "Ensure at-spi2-core is installed and the session bus is running".into(),
            },
            DesktopError {
                session_id: "sess-003".into(),
                source: "compositor".into(),
                capability: "screenshot".into(),
                code: "COMPOSITOR_NOT_RUNNING".into(),
                message: "No Wayland or X11 compositor detected".into(),
                recovery_hint: "Start a compositor (e.g., sway, mutter) or set DISPLAY/WAYLAND_DISPLAY".into(),
            },
            DesktopError {
                session_id: "sess-004".into(),
                source: "rustdesk".into(),
                capability: "remote_view".into(),
                code: "RUSTDESK_DISCONNECTED".into(),
                message: "RustDesk relay connection lost after 30s timeout".into(),
                recovery_hint: "Check network connectivity and retry with `ah desktop remote-view reconnect`".into(),
            },
            DesktopError {
                session_id: "sess-005".into(),
                source: "compositor".into(),
                capability: "screenshot".into(),
                code: "SCREENSHOT_PERMISSION_DENIED".into(),
                message: "Screenshot capture denied by compositor security policy".into(),
                recovery_hint: "Grant screenshot permission via the compositor settings or use xdg-desktop-portal".into(),
            },
            DesktopError {
                session_id: "sess-006".into(),
                source: "appium".into(),
                capability: "tree.write".into(),
                code: "ELEMENT_NOT_FOUND".into(),
                message: "Element at path /app/frame/button[3] no longer exists in the tree".into(),
                recovery_hint: "Re-read the tree with desktop_get_tree and use an updated element path".into(),
            },
            DesktopError {
                session_id: "sess-007".into(),
                source: "script".into(),
                capability: "script".into(),
                code: "SCRIPT_TIMEOUT".into(),
                message: "Script execution exceeded 30s timeout".into(),
                recovery_hint: "Reduce script complexity or increase timeout via --script-timeout".into(),
            },
        ];

        for error in &failure_modes {
            // All required fields are present and non-empty
            assert!(!error.session_id.is_empty(), "session_id must not be empty");
            assert!(!error.source.is_empty(), "source must not be empty");
            assert!(!error.capability.is_empty(), "capability must not be empty");
            assert!(!error.code.is_empty(), "code must not be empty");
            assert!(!error.message.is_empty(), "message must not be empty");
            assert!(
                !error.recovery_hint.is_empty(),
                "recovery_hint must not be empty"
            );

            // Round-trip serialization
            let json = serde_json::to_string(error).unwrap();
            let deserialized: DesktopError = serde_json::from_str(&json).unwrap();
            assert_eq!(*error, deserialized);

            // camelCase field names in JSON
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            let obj = value.as_object().unwrap();
            assert!(obj.contains_key("sessionId"));
            assert!(obj.contains_key("recoveryHint"));
            assert!(!obj.contains_key("session_id"));
            assert!(!obj.contains_key("recovery_hint"));
        }

        // Wrap in DesktopResult and verify round-trip
        let result = DesktopResult {
            session_id: "sess-001".into(),
            command: "desktop_get_tree".into(),
            success: false,
            data: None,
            error: Some(failure_modes[0].clone()),
        };
        let json = serde_json::to_string(&result).unwrap();
        let deserialized: DesktopResult = serde_json::from_str(&json).unwrap();
        assert!(!deserialized.success);
        assert!(deserialized.error.is_some());
        assert!(deserialized.data.is_none());

        // Verify invalid payloads are rejected: missing required fields
        let incomplete_json = r#"{"sessionId": "s1", "source": "appium"}"#;
        assert!(serde_json::from_str::<DesktopError>(incomplete_json).is_err());

        let missing_source = r#"{
            "sessionId": "s1",
            "capability": "tree.read",
            "code": "X",
            "message": "m",
            "recoveryHint": "h"
        }"#;
        assert!(serde_json::from_str::<DesktopError>(missing_source).is_err());

        let missing_capability = r#"{
            "sessionId": "s1",
            "source": "appium",
            "code": "X",
            "message": "m",
            "recoveryHint": "h"
        }"#;
        assert!(serde_json::from_str::<DesktopError>(missing_capability).is_err());

        let missing_recovery = r#"{
            "sessionId": "s1",
            "source": "appium",
            "capability": "tree.read",
            "code": "X",
            "message": "m"
        }"#;
        assert!(serde_json::from_str::<DesktopError>(missing_recovery).is_err());
    }

    // -----------------------------------------------------------------------
    // test_read_node_contract_validates
    // -----------------------------------------------------------------------

    #[test]
    fn test_read_node_contract_validates() {
        // ---- Linux/GTK fixture ----
        let linux_gtk_tree = AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "GTK Test App".into(),
            states: vec!["enabled".into()],
            value: None,
            text: None,
            bounds: Some([0.0, 0.0, 1920.0, 1080.0]),
            actions: vec![],
            children: vec![AccessibilityNode {
                path: "/app/frame[0]".into(),
                role: "frame".into(),
                name: "Main Window".into(),
                states: vec!["enabled".into(), "focusable".into(), "focused".into()],
                value: None,
                text: None,
                bounds: Some([100.0, 100.0, 800.0, 600.0]),
                actions: vec!["activate".into(), "close".into()],
                children: vec![
                    AccessibilityNode {
                        path: "/app/frame[0]/label[0]".into(),
                        role: "label".into(),
                        name: "Username".into(),
                        states: vec!["enabled".into()],
                        value: None,
                        text: Some("Username".into()),
                        bounds: Some([120.0, 150.0, 80.0, 20.0]),
                        actions: vec![],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/frame[0]/text[0]".into(),
                        role: "text".into(),
                        name: "Username Entry".into(),
                        states: vec!["enabled".into(), "focusable".into(), "editable".into()],
                        value: Some("admin".into()),
                        text: Some("admin".into()),
                        bounds: Some([210.0, 150.0, 200.0, 24.0]),
                        actions: vec!["focus".into(), "clear".into()],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/frame[0]/button[0]".into(),
                        role: "push button".into(),
                        name: "Submit".into(),
                        states: vec!["enabled".into(), "focusable".into()],
                        value: None,
                        text: None,
                        bounds: Some([210.0, 200.0, 100.0, 30.0]),
                        actions: vec!["click".into(), "focus".into()],
                        children: vec![],
                    },
                ],
            }],
        };

        // ---- Electron fixture ----
        let electron_tree = AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "Electron App".into(),
            states: vec!["enabled".into()],
            value: None,
            text: None,
            bounds: Some([0.0, 0.0, 1280.0, 720.0]),
            actions: vec![],
            children: vec![AccessibilityNode {
                path: "/app/frame[0]".into(),
                role: "frame".into(),
                name: "Main Window".into(),
                states: vec!["enabled".into(), "focusable".into()],
                value: None,
                text: None,
                bounds: Some([0.0, 0.0, 1280.0, 720.0]),
                actions: vec!["activate".into()],
                children: vec![
                    AccessibilityNode {
                        path: "/app/frame[0]/text[0]".into(),
                        role: "text".into(),
                        name: "Search".into(),
                        states: vec!["enabled".into(), "focusable".into(), "editable".into()],
                        value: Some("".into()),
                        text: None,
                        bounds: Some([50.0, 20.0, 400.0, 28.0]),
                        actions: vec!["focus".into(), "clear".into()],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/frame[0]/button[0]".into(),
                        role: "push button".into(),
                        name: "Go".into(),
                        states: vec!["enabled".into(), "focusable".into()],
                        value: None,
                        text: None,
                        bounds: Some([460.0, 20.0, 60.0, 28.0]),
                        actions: vec!["click".into()],
                        children: vec![],
                    },
                ],
            }],
        };

        // ---- macOS/AppKit fixture ----
        let macos_tree = AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "AppKit App".into(),
            states: vec!["enabled".into()],
            value: None,
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![AccessibilityNode {
                path: "/app/window[0]".into(),
                role: "window".into(),
                name: "Preferences".into(),
                states: vec!["enabled".into(), "focusable".into(), "focused".into()],
                value: None,
                text: None,
                bounds: Some([200.0, 100.0, 600.0, 400.0]),
                actions: vec!["raise".into(), "close".into()],
                children: vec![
                    AccessibilityNode {
                        path: "/app/window[0]/label[0]".into(),
                        role: "static text".into(),
                        name: "General".into(),
                        states: vec!["enabled".into()],
                        value: None,
                        text: Some("General".into()),
                        bounds: Some([220.0, 120.0, 60.0, 18.0]),
                        actions: vec![],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/window[0]/checkbox[0]".into(),
                        role: "check box".into(),
                        name: "Enable notifications".into(),
                        states: vec!["enabled".into(), "focusable".into(), "checked".into()],
                        value: Some("1".into()),
                        text: None,
                        bounds: Some([220.0, 150.0, 180.0, 20.0]),
                        actions: vec!["click".into(), "focus".into()],
                        children: vec![],
                    },
                ],
            }],
        };

        // ---- Windows/WPF fixture ----
        let windows_tree = AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "WPF App".into(),
            states: vec!["enabled".into()],
            value: None,
            text: None,
            bounds: Some([0.0, 0.0, 1920.0, 1080.0]),
            actions: vec![],
            children: vec![AccessibilityNode {
                path: "/app/window[0]".into(),
                role: "window".into(),
                name: "Dashboard".into(),
                states: vec!["enabled".into(), "focusable".into(), "focused".into()],
                value: None,
                text: None,
                bounds: Some([100.0, 50.0, 1024.0, 768.0]),
                actions: vec!["activate".into(), "close".into(), "minimize".into()],
                children: vec![
                    AccessibilityNode {
                        path: "/app/window[0]/slider[0]".into(),
                        role: "slider".into(),
                        name: "Volume".into(),
                        states: vec!["enabled".into(), "focusable".into()],
                        value: Some("75".into()),
                        text: None,
                        bounds: Some([200.0, 300.0, 300.0, 30.0]),
                        actions: vec!["focus".into(), "set_value".into()],
                        children: vec![],
                    },
                    AccessibilityNode {
                        path: "/app/window[0]/button[0]".into(),
                        role: "push button".into(),
                        name: "Apply".into(),
                        states: vec!["enabled".into(), "focusable".into()],
                        value: None,
                        text: None,
                        bounds: Some([800.0, 700.0, 100.0, 30.0]),
                        actions: vec!["click".into(), "focus".into()],
                        children: vec![],
                    },
                ],
            }],
        };

        let fixtures = [
            ("Linux/GTK", &linux_gtk_tree),
            ("Electron", &electron_tree),
            ("macOS/AppKit", &macos_tree),
            ("Windows/WPF", &windows_tree),
        ];

        for (platform, tree) in &fixtures {
            // Verify round-trip serialization
            let json = serde_json::to_string_pretty(tree).unwrap();
            let deserialized: AccessibilityNode = serde_json::from_str(&json).unwrap();
            assert_eq!(*tree, &deserialized, "Round-trip failed for {platform}");

            // Verify camelCase in output
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            let obj = value.as_object().unwrap();
            assert!(obj.contains_key("path"), "{platform}: missing 'path'");
            assert!(obj.contains_key("role"), "{platform}: missing 'role'");
            assert!(obj.contains_key("name"), "{platform}: missing 'name'");
            assert!(obj.contains_key("states"), "{platform}: missing 'states'");
            assert!(obj.contains_key("actions"), "{platform}: missing 'actions'");

            // Walk the tree and verify every node has required fields
            fn validate_node(node: &AccessibilityNode, platform: &str) {
                assert!(!node.path.is_empty(), "{platform}: path must not be empty");
                assert!(!node.role.is_empty(), "{platform}: role must not be empty");
                // name can be empty for some nodes, but must be present
                // states and actions are present as Vec (possibly empty)

                for child in &node.children {
                    validate_node(child, platform);
                }
            }
            validate_node(tree, platform);
        }

        // Verify optional fields serialize correctly: node with all optional fields
        let full_node = AccessibilityNode {
            path: "/app/text[0]".into(),
            role: "text".into(),
            name: "Full Node".into(),
            states: vec!["enabled".into()],
            value: Some("42".into()),
            text: Some("hello".into()),
            bounds: Some([10.0, 20.0, 100.0, 50.0]),
            actions: vec!["focus".into()],
            children: vec![],
        };
        let json = serde_json::to_string(&full_node).unwrap();
        assert!(json.contains("\"value\""));
        assert!(json.contains("\"text\""));
        assert!(json.contains("\"bounds\""));

        // Verify optional fields are omitted when None
        let minimal_node = AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "App".into(),
            states: vec![],
            value: None,
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![],
        };
        let json = serde_json::to_string(&minimal_node).unwrap();
        assert!(!json.contains("\"value\""));
        assert!(!json.contains("\"text\""));
        assert!(!json.contains("\"bounds\""));

        // Verify children default to empty vec when missing from JSON
        let no_children_json = r#"{
            "path": "/app",
            "role": "application",
            "name": "App",
            "states": [],
            "actions": []
        }"#;
        let node: AccessibilityNode = serde_json::from_str(no_children_json).unwrap();
        assert!(node.children.is_empty());
        assert!(node.value.is_none());
        assert!(node.text.is_none());
        assert!(node.bounds.is_none());

        // Verify invalid payloads are rejected
        let missing_role = r#"{"path": "/app", "name": "X", "states": [], "actions": []}"#;
        assert!(serde_json::from_str::<AccessibilityNode>(missing_role).is_err());

        let missing_path = r#"{"role": "app", "name": "X", "states": [], "actions": []}"#;
        assert!(serde_json::from_str::<AccessibilityNode>(missing_path).is_err());
    }

    // -----------------------------------------------------------------------
    // Additional coverage
    // -----------------------------------------------------------------------

    #[test]
    fn test_desktop_result_success_payload() {
        let tree = AccessibilityNode {
            path: "/app".into(),
            role: "application".into(),
            name: "Test".into(),
            states: vec!["enabled".into()],
            value: None,
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![],
        };

        let result = DesktopResult {
            session_id: "sess-100".into(),
            command: "desktop_get_tree".into(),
            success: true,
            data: Some(serde_json::to_value(&tree).unwrap()),
            error: None,
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: DesktopResult = serde_json::from_str(&json).unwrap();
        assert!(deserialized.success);
        assert!(deserialized.data.is_some());
        assert!(deserialized.error.is_none());

        // Data should not contain "error" key
        assert!(!json.contains("\"error\""));
    }

    #[test]
    fn test_command_requirements_complete() {
        let reqs = command_requirements();

        // Every command must have at least one required capability
        for req in &reqs {
            assert!(!req.command.is_empty());
            assert!(
                !req.requires.is_empty(),
                "Command {} must declare at least one capability",
                req.command
            );
        }

        // Verify specific known commands are present
        let commands: Vec<&str> = reqs.iter().map(|r| r.command.as_str()).collect();
        assert!(commands.contains(&"desktop_get_tree"));
        assert!(commands.contains(&"desktop_find_elements"));
        assert!(commands.contains(&"desktop_get_element"));
        assert!(commands.contains(&"desktop_get_text"));
        assert!(commands.contains(&"desktop_screenshot"));

        // Round-trip serialization
        let json = serde_json::to_string(&reqs).unwrap();
        let deserialized: Vec<CommandCapabilityRequirement> = serde_json::from_str(&json).unwrap();
        assert_eq!(reqs, deserialized);
    }
}

/// What `ah desktop list-apps --json` reports on macOS.
///
/// Deliberately *not* `convenience::AppInfo` (Linux): that is the Linux AT-SPI
/// shape (`role`, `states`, `childCount`), read out of an accessibility tree,
/// and macOS's Launch Services enumeration has none of those fields. There is
/// no shared cross-platform `list-apps` schema to reuse the way M1.c's
/// `ArtifactManifest` is shared across the capture verbs — so rather than
/// inventing one from the macOS side, this names the shape macOS already
/// printed, in one place, so the two legs of the M3.c isolated dispatch have a
/// single definition to agree on.
///
/// `deny_unknown_fields`, for the same reason `WindowInfo` carries it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacAppSummary {
    /// Display name, as Launch Services knows it.
    pub name: String,
    /// Process id.
    pub pid: i32,
}

/// A window belonging to an application, as needed for window verification.
///
/// `Deserialize` and `deny_unknown_fields` are here for the M3.c dispatch
/// boundary: when `ah desktop windows` is dispatched into the isolated session,
/// the outer leg re-parses the inner leg's `--json` through *this* type rather
/// than treating it as opaque JSON, so an inner leg that printed anything else
/// — prose, an error, another verb's payload, a macOS-only extra field — fails
/// at the boundary instead of being handed to the caller. Unlike M1.c's
/// `ah_domain_types::desktop_artifacts::ArtifactManifest`, which is shared
/// cross-platform and therefore cannot carry `deny_unknown_fields` from the
/// macOS side alone, this type is shared by the routed daemon path on every
/// platform, so the boundary can be strict in both directions.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInfo {
    /// Owning application name.
    pub app: String,
    /// Window title.
    pub title: String,
    /// `AXDocument` when the application publishes one — the unambiguous
    /// workspace identity for editor windows.
    pub document: Option<String>,
    /// Whether this window currently holds focus.
    pub focused: bool,
    /// `[x, y, width, height]` in screen coordinates.
    pub bounds: Option<[f64; 4]>,
    /// The process that owns the window (M11, a contract minor). Absent in
    /// listings written before the minor, so it defaults to `None`.
    #[serde(default)]
    pub pid: Option<i64>,
    /// A stable id of the window, for `focus-window` (M11, a contract minor).
    /// Absent before the minor, so it defaults to `None`.
    #[serde(default, rename = "windowId")]
    pub window_id: Option<String>,
}

/// Tests of the window-identity minor of the desktop listing (M11): the
/// listing names the owning process and a stable window id, and a listing
/// written before the minor still parses.
#[cfg(test)]
mod window_identity_tests {
    use super::WindowInfo;

    fn window() -> WindowInfo {
        WindowInfo {
            app: "Terminal".to_string(),
            title: "ah:d1 · work".to_string(),
            document: None,
            focused: true,
            bounds: None,
            pid: Some(4321),
            window_id: Some("w-42".to_string()),
        }
    }

    #[test]
    fn the_listing_names_the_pid_and_the_window_id() {
        let json = serde_json::to_value(window()).expect("serializes");
        assert_eq!(json["pid"], 4321);
        assert_eq!(json["windowId"], "w-42");
    }

    #[test]
    fn a_listing_from_before_the_minor_still_parses_with_no_identity() {
        let before =
            r#"{"app":"Terminal","title":"zsh","document":null,"focused":false,"bounds":null}"#;
        let parsed: WindowInfo = serde_json::from_str(before).expect("parses");
        assert_eq!(parsed.pid, None);
        assert_eq!(parsed.window_id, None);
    }

    #[test]
    fn an_unknown_field_is_still_refused_at_the_boundary() {
        let extra = r#"{"app":"Terminal","title":"zsh","document":null,"focused":false,"bounds":null,"surprise":1}"#;
        assert!(serde_json::from_str::<WindowInfo>(extra).is_err());
    }
}
