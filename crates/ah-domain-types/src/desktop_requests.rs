// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared request model for desktop automation.
//!
//! [`DesktopRequest`] is the single enum through which both the CLI
//! (`ah desktop <subcommand>`) and the MCP server dispatch desktop
//! operations.  Having one canonical request type guarantees that the
//! two entry points always accept the same parameters and produce the
//! same results.

use crate::desktop_cadence::{MouseMotionOpts, TypingCadenceOpts};
use crate::remote_view::RemoteViewProvider;
use serde::{Deserialize, Serialize};

/// A desktop automation request.
///
/// Both CLI subcommands and MCP tool calls are converted into this enum
/// before being dispatched to the platform-specific substrate.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "command", rename_all = "camelCase")]
pub enum DesktopRequest {
    /// Return the accessibility tree (`desktop_get_tree`).
    GetTree {
        /// Target application name (optional, defaults to entire desktop).
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
        /// Maximum tree depth.
        #[serde(skip_serializing_if = "Option::is_none")]
        max_depth: Option<u32>,
    },

    /// Find elements matching role, name, or state filters (`desktop_find_elements`).
    FindElements {
        #[serde(skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
    },

    /// Get details about a specific element by path (`desktop_get_element`).
    GetElement {
        /// Element path (e.g., "/app/frame/button[0]").
        path: String,
    },

    /// Get text content of an element (`desktop_get_text`).
    GetText {
        /// Element path.
        path: String,
    },

    /// Invoke an accessibility action on an element (`desktop_do_action`).
    DoAction {
        /// Element path.
        path: String,
        /// Action to invoke (click, activate, set_value, etc.).
        action: String,
        /// Optional value for actions that need one.
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },

    /// Set keyboard focus to an element (`desktop_focus`).
    Focus {
        /// Element path.
        path: String,
    },

    /// Type text at current focus (`desktop_type`).
    Type {
        /// Text to type.
        text: String,
        /// Optional human-cadence options for the typing rhythm. When
        /// `None`, the runtime defaults to the platform's untimed
        /// `sendKeys` fast-path. See [`TypingCadenceOpts`] for the
        /// preset/override layering rules and the backend-strictness
        /// hint. (Computer-Use M8.a, Phase D.)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cadence: Option<TypingCadenceOpts>,
    },

    /// Press a key combination (`desktop_key`).
    Key {
        /// Key combination (e.g., "ctrl+s", "Return").
        key: String,
    },

    /// Click at screen coordinates (`desktop_click`).
    Click {
        x: f64,
        y: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        button: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        modifiers: Option<String>,
        /// Optional human-cadence options for the cursor's path to the
        /// click point. When `None`, the runtime jumps the cursor
        /// directly to `(x, y)`. (Computer-Use M8.a, Phase D.)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        motion: Option<MouseMotionOpts>,
    },

    /// Scroll at screen coordinates (`desktop_scroll`).
    Scroll {
        #[serde(skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        /// Scroll direction: "up", "down", "left", "right".
        direction: String,
        /// Scroll amount in pixels.
        amount: u32,
    },

    /// Drag from one coordinate to another (`desktop_drag`).
    Drag {
        /// Start coordinates `[x, y]`.
        from: [f64; 2],
        /// End coordinates `[x, y]`.
        to: [f64; 2],
        /// Optional human-cadence options for the drag path. When
        /// `None`, the runtime uses a straight-line drag. (Computer-Use
        /// M8.a, Phase D.)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        motion: Option<MouseMotionOpts>,
    },

    /// Execute a desktop automation script (`desktop_run_script`).
    RunScript {
        /// Script source code.
        script: String,
    },

    /// Launch an app and wait for it in the tree (`desktop_launch`).
    Launch {
        /// Command to execute.
        program: String,
        /// Optional arguments.
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<Vec<String>>,
    },

    /// List running apps with accessibility status (`desktop_list_apps`).
    ListApps,

    /// Wait for a condition to be met (`desktop_wait`).
    Wait {
        /// Condition string (e.g., "role:button,name:Save").
        condition: String,
        /// Timeout in seconds.
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
    },

    /// Take a screenshot (placeholder for M2.e).
    Screenshot {
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        region: Option<[f64; 4]>,
    },

    /// Run OCR on a region (placeholder for M2.f).
    Ocr {
        #[serde(skip_serializing_if = "Option::is_none")]
        region: Option<[f64; 4]>,
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
    },

    // -- Screen reader commands (M2.g1/g2/g3) --
    /// Start speech capture (`desktop_sr_start`).
    SrStart {
        /// Unix socket path for NDJSON output.
        #[serde(skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },

    /// Stop speech capture (`desktop_sr_stop`).
    SrStop {
        /// Unix socket path.
        #[serde(skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },

    /// Get all captured speech events (`desktop_sr_get_speech`).
    SrGetSpeech {
        /// Filter by event kind.
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        /// Unix socket path.
        #[serde(skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },

    /// Get the most recent utterance (`desktop_sr_last_utterance`).
    SrLastUtterance {
        /// Unix socket path.
        #[serde(skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },

    /// Send a navigation command to Orca (`desktop_sr_navigate`).
    SrNavigate {
        /// Direction: next, previous, or read_all.
        direction: String,
        /// Target application name.
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
    },

    /// Speak a specific element via AT-SPI (`desktop_sr_speak_element`).
    SrSpeakElement {
        /// Element path.
        path: String,
        /// Target application name.
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
    },

    // -- Session-scoped remote view (M2.e) --
    //
    // # Why these three are in the shared vocabulary, and `Windows` is not
    //
    // [`DesktopRequest`] is the *cross-platform* half of the desktop verbs:
    // being in it is a claim that both substrates produce the request's result,
    // which is what makes "the CLI and the MCP server accept the same
    // parameters" a contract rather than a coincidence. A `Windows` variant was
    // refused on exactly that test — `ah desktop windows` has no Linux
    // implementation at all, so the variant would have claimed a contract
    // nothing on Linux produces (see
    // `ah-cli::use_cmd::desktop::mcp_tools::WindowsToolRequest`).
    //
    // Remote view passes the test the listings failed. M1.d's
    // [`crate::remote_view::RemoteViewOperations`] is provider-neutral by
    // construction and already has **two** providers behind it:
    // [`RemoteViewProvider::Rustdesk`], the cross-platform intervention path,
    // and [`RemoteViewProvider::Wayvnc`], the Linux wlroots/VNC fallback. So a
    // remote-view request is legitimate cross-platform vocabulary: a Linux
    // caller has a provider that answers it, which is the thing `windows` could
    // not say.
    //
    // # The session key is load-bearing, and that is why it is a `String`
    //
    // `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
    // #3 retired the globally reachable ad-hoc remote-view session: a surface
    // must be created, scoped and torn down through an owner, never through an
    // ambient "the" surface. For `ah desktop` the owner is the M1.a1
    // `DesktopSession` and the key is its `sessionId`.
    //
    // `session` is therefore a plain `String` and not an `Option<String>`: the
    // type itself refuses to describe a remote-view request that names no
    // session, so the *only* place a defaulted surface could be reintroduced is
    // the JSON mapping — one boundary to guard rather than every call site. The
    // CLI verb's own `--session` is optional only because it falls back to
    // `AH_DESKTOP_SESSION` and then bails; over MCP there is no such process
    // environment to speak for the caller, so the request carries the key or it
    // is not a request.
    /// Start a remote-view host for one desktop session
    /// (`desktop_remote_view_start`).
    RemoteViewStart {
        /// Desktop session id or name that owns the surface. Never optional:
        /// see the note above this variant.
        session: String,
        /// Provider to launch. `None` means the [`RemoteViewProvider::Rustdesk`]
        /// default, matching the CLI flag's `default_value`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<RemoteViewProvider>,
        /// Self-hosted relay/signalling endpoint (RustDesk hbbs/hbbr), or the
        /// `host:port` wayvnc binds to.
        server_endpoint: String,
        /// Access password/token for the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access_token: Option<String>,
        /// Browser client URL to record on the surface entry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        web_client_url: Option<String>,
    },

    /// Stop the remote-view host owned by one desktop session
    /// (`desktop_remote_view_stop`).
    RemoteViewStop {
        /// Desktop session id or name whose surface is stopped.
        session: String,
    },

    /// Report the remote-view surface owned by one desktop session
    /// (`desktop_remote_view_status`).
    ///
    /// Named for the verb, not for [`crate::remote_view::RemoteViewStatus`] —
    /// this is the *request*; that type is part of what the request answers
    /// with.
    RemoteViewStatus {
        /// Desktop session id or name to report.
        session: String,
    },

    /// Assert expected text was spoken (`desktop_sr_assert_speech`).
    SrAssertSpeech {
        /// Expected text (substring match).
        expected: String,
        /// Timeout in seconds.
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout: Option<u64>,
        /// Unix socket path.
        #[serde(skip_serializing_if = "Option::is_none")]
        socket: Option<String>,
    },
}

impl DesktopRequest {
    /// Returns the MCP tool name for this request variant.
    pub fn mcp_tool_name(&self) -> &'static str {
        match self {
            Self::GetTree { .. } => "desktop_get_tree",
            Self::FindElements { .. } => "desktop_find_elements",
            Self::GetElement { .. } => "desktop_get_element",
            Self::GetText { .. } => "desktop_get_text",
            Self::DoAction { .. } => "desktop_do_action",
            Self::Focus { .. } => "desktop_focus",
            Self::Type { .. } => "desktop_type",
            Self::Key { .. } => "desktop_key",
            Self::Click { .. } => "desktop_click",
            Self::Scroll { .. } => "desktop_scroll",
            Self::Drag { .. } => "desktop_drag",
            Self::RunScript { .. } => "desktop_run_script",
            Self::Launch { .. } => "desktop_launch",
            Self::ListApps => "desktop_list_apps",
            Self::Wait { .. } => "desktop_wait",
            Self::Screenshot { .. } => "desktop_screenshot",
            Self::Ocr { .. } => "desktop_ocr",
            Self::SrStart { .. } => "desktop_sr_start",
            Self::SrStop { .. } => "desktop_sr_stop",
            Self::SrGetSpeech { .. } => "desktop_sr_get_speech",
            Self::SrLastUtterance { .. } => "desktop_sr_last_utterance",
            Self::SrNavigate { .. } => "desktop_sr_navigate",
            Self::SrSpeakElement { .. } => "desktop_sr_speak_element",
            Self::SrAssertSpeech { .. } => "desktop_sr_assert_speech",
            Self::RemoteViewStart { .. } => "desktop_remote_view_start",
            Self::RemoteViewStop { .. } => "desktop_remote_view_stop",
            Self::RemoteViewStatus { .. } => "desktop_remote_view_status",
        }
    }

    /// Returns the CLI subcommand equivalent for this request.
    pub fn cli_equivalent(&self) -> String {
        match self {
            Self::GetTree { app, max_depth } => {
                let mut cmd = "ah desktop tree --json".to_string();
                if let Some(a) = app {
                    cmd.push_str(&format!(" --app {}", a));
                }
                if let Some(d) = max_depth {
                    cmd.push_str(&format!(" --max-depth {}", d));
                }
                cmd
            }
            Self::FindElements {
                role,
                name,
                state,
                app,
            } => {
                let mut cmd = "ah desktop find --json".to_string();
                if let Some(r) = role {
                    cmd.push_str(&format!(" --role {}", r));
                }
                if let Some(n) = name {
                    cmd.push_str(&format!(" --name {}", n));
                }
                if let Some(s) = state {
                    cmd.push_str(&format!(" --state {}", s));
                }
                if let Some(a) = app {
                    cmd.push_str(&format!(" --app {}", a));
                }
                cmd
            }
            Self::GetElement { path } => format!("ah desktop element {} --json", path),
            Self::GetText { path } => format!("ah desktop text {}", path),
            Self::DoAction {
                path,
                action,
                value,
            } => {
                let mut cmd = format!("ah desktop action {} {} --json", path, action);
                if let Some(v) = value {
                    cmd.push_str(&format!(" --value {}", v));
                }
                cmd
            }
            Self::Focus { path } => format!("ah desktop focus {} --json", path),
            Self::Type { text, .. } => format!("ah desktop type {} --json", text),
            Self::Key { key } => format!("ah desktop key {} --json", key),
            Self::Click { x, y, .. } => format!("ah desktop click {} {} --json", x, y),
            Self::Scroll {
                direction, amount, ..
            } => {
                format!(
                    "ah desktop scroll --direction {} --amount {} --json",
                    direction, amount
                )
            }
            Self::Drag { from, to, .. } => format!(
                "ah desktop drag --from {},{} --to {},{} --json",
                from[0], from[1], to[0], to[1]
            ),
            Self::RunScript { .. } => "ah desktop run-script --json".to_string(),
            Self::Launch { program, args } => {
                let mut cmd = format!("ah desktop launch {}", program);
                if let Some(a) = args {
                    for arg in a {
                        cmd.push(' ');
                        cmd.push_str(arg);
                    }
                }
                cmd
            }
            Self::ListApps => "ah desktop list-apps --json".to_string(),
            Self::Wait {
                condition, timeout, ..
            } => {
                let mut cmd = format!("ah desktop wait {} --json", condition);
                if let Some(t) = timeout {
                    cmd.push_str(&format!(" --timeout {}", t));
                }
                cmd
            }
            Self::Screenshot { .. } => "ah desktop screenshot --json".to_string(),
            Self::Ocr { .. } => "ah desktop ocr --json".to_string(),
            Self::SrStart { .. } => "ah desktop sr-start --json".to_string(),
            Self::SrStop { .. } => "ah desktop sr-stop --json".to_string(),
            Self::SrGetSpeech { kind, .. } => {
                let mut cmd = "ah desktop sr-get-speech --json".to_string();
                if let Some(k) = kind {
                    cmd.push_str(&format!(" --kind {}", k));
                }
                cmd
            }
            Self::SrLastUtterance { .. } => "ah desktop sr-last-utterance --json".to_string(),
            Self::SrNavigate { direction, app } => {
                let mut cmd = format!("ah desktop sr-navigate {} --json", direction);
                if let Some(a) = app {
                    cmd.push_str(&format!(" --app {}", a));
                }
                cmd
            }
            Self::SrSpeakElement { path, app } => {
                let mut cmd = format!("ah desktop sr-speak-element {} --json", path);
                if let Some(a) = app {
                    cmd.push_str(&format!(" --app {}", a));
                }
                cmd
            }
            Self::SrAssertSpeech {
                expected, timeout, ..
            } => {
                let mut cmd = format!("ah desktop sr-assert-speech {} --json", expected);
                if let Some(t) = timeout {
                    cmd.push_str(&format!(" --timeout {}", t));
                }
                cmd
            }
            Self::RemoteViewStart {
                session,
                provider,
                server_endpoint,
                access_token,
                web_client_url,
            } => {
                // `ah desktop session remote-view`, not `ah desktop
                // remote-view`: the latter is the retired global surface.
                let mut cmd = format!(
                    "ah desktop session remote-view start --session {} --server-endpoint {}",
                    session, server_endpoint
                );
                if let Some(p) = provider {
                    cmd.push_str(&format!(" --provider {}", p.as_str()));
                }
                if access_token.is_some() {
                    // The value is deliberately not echoed: this string is a
                    // human-facing "the CLI spelling of what you just asked
                    // for" hint, and the host's access password has no business
                    // in one.
                    cmd.push_str(" --access-token <token>");
                }
                if let Some(url) = web_client_url {
                    cmd.push_str(&format!(" --web-client-url {}", url));
                }
                cmd.push_str(" --json");
                cmd
            }
            Self::RemoteViewStop { session } => format!(
                "ah desktop session remote-view stop --session {} --json",
                session
            ),
            Self::RemoteViewStatus { session } => format!(
                "ah desktop session remote-view status --session {} --json",
                session
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_desktop_request_serialization_roundtrip() {
        let requests = vec![
            DesktopRequest::GetTree {
                app: Some("Firefox".into()),
                max_depth: Some(5),
            },
            DesktopRequest::FindElements {
                role: Some("push button".into()),
                name: Some("Submit".into()),
                state: None,
                app: None,
            },
            DesktopRequest::GetElement {
                path: "/app/frame[0]/button[0]".into(),
            },
            DesktopRequest::GetText {
                path: "/app/frame[0]/text[0]".into(),
            },
            DesktopRequest::DoAction {
                path: "/app/frame[0]/button[0]".into(),
                action: "click".into(),
                value: None,
            },
            DesktopRequest::Focus {
                path: "/app/frame[0]/text[0]".into(),
            },
            DesktopRequest::Type {
                text: "hello world".into(),
                cadence: None,
            },
            DesktopRequest::Key {
                key: "ctrl+s".into(),
            },
            DesktopRequest::Click {
                x: 100.0,
                y: 200.0,
                button: Some("left".into()),
                modifiers: None,
                motion: None,
            },
            DesktopRequest::Scroll {
                x: Some(50.0),
                y: Some(100.0),
                direction: "down".into(),
                amount: 120,
            },
            DesktopRequest::Drag {
                from: [10.0, 20.0],
                to: [300.0, 400.0],
                motion: None,
            },
            DesktopRequest::RunScript {
                script: "return await desktop.getTree();".into(),
            },
            DesktopRequest::Launch {
                program: "firefox".into(),
                args: Some(vec!["--new-window".into()]),
            },
            DesktopRequest::ListApps,
            DesktopRequest::Wait {
                condition: "role:button,name:OK".into(),
                timeout: Some(30),
            },
            DesktopRequest::Screenshot {
                app: None,
                region: Some([0.0, 0.0, 1920.0, 1080.0]),
            },
            DesktopRequest::Ocr {
                region: None,
                app: Some("Firefox".into()),
            },
            DesktopRequest::SrStart {
                socket: Some("/tmp/test.sock".into()),
            },
            DesktopRequest::SrStop { socket: None },
            DesktopRequest::SrGetSpeech {
                kind: Some("navigation".into()),
                socket: None,
            },
            DesktopRequest::SrLastUtterance { socket: None },
            DesktopRequest::SrNavigate {
                direction: "next".into(),
                app: None,
            },
            DesktopRequest::SrSpeakElement {
                path: "/app/button[0]".into(),
                app: Some("TestApp".into()),
            },
            DesktopRequest::SrAssertSpeech {
                expected: "Login".into(),
                timeout: Some(10),
                socket: None,
            },
            DesktopRequest::RemoteViewStart {
                session: "d-abc".into(),
                provider: Some(crate::remote_view::RemoteViewProvider::Wayvnc),
                server_endpoint: "relay.example.com:21116".into(),
                access_token: Some("tok".into()),
                web_client_url: Some("https://web.example.com/".into()),
            },
            DesktopRequest::RemoteViewStop {
                session: "d-abc".into(),
            },
            DesktopRequest::RemoteViewStatus {
                session: "d-abc".into(),
            },
        ];

        for req in &requests {
            let json = serde_json::to_string(req).expect("serialization should succeed");
            let deserialized: DesktopRequest =
                serde_json::from_str(&json).expect("deserialization should succeed");
            assert_eq!(
                req,
                &deserialized,
                "round-trip failed for {:?}",
                req.mcp_tool_name()
            );
        }
    }

    #[test]
    fn test_mcp_tool_names_are_unique() {
        let requests = vec![
            DesktopRequest::GetTree {
                app: None,
                max_depth: None,
            },
            DesktopRequest::FindElements {
                role: None,
                name: None,
                state: None,
                app: None,
            },
            DesktopRequest::GetElement {
                path: String::new(),
            },
            DesktopRequest::GetText {
                path: String::new(),
            },
            DesktopRequest::DoAction {
                path: String::new(),
                action: String::new(),
                value: None,
            },
            DesktopRequest::Focus {
                path: String::new(),
            },
            DesktopRequest::Type {
                text: String::new(),
                cadence: None,
            },
            DesktopRequest::Key { key: String::new() },
            DesktopRequest::Click {
                x: 0.0,
                y: 0.0,
                button: None,
                modifiers: None,
                motion: None,
            },
            DesktopRequest::Scroll {
                x: None,
                y: None,
                direction: String::new(),
                amount: 0,
            },
            DesktopRequest::Drag {
                from: [0.0, 0.0],
                to: [0.0, 0.0],
                motion: None,
            },
            DesktopRequest::RunScript {
                script: String::new(),
            },
            DesktopRequest::Launch {
                program: String::new(),
                args: None,
            },
            DesktopRequest::ListApps,
            DesktopRequest::Wait {
                condition: String::new(),
                timeout: None,
            },
            DesktopRequest::Screenshot {
                app: None,
                region: None,
            },
            DesktopRequest::Ocr {
                region: None,
                app: None,
            },
            DesktopRequest::SrStart { socket: None },
            DesktopRequest::SrStop { socket: None },
            DesktopRequest::SrGetSpeech {
                kind: None,
                socket: None,
            },
            DesktopRequest::SrLastUtterance { socket: None },
            DesktopRequest::SrNavigate {
                direction: "next".into(),
                app: None,
            },
            DesktopRequest::SrSpeakElement {
                path: String::new(),
                app: None,
            },
            DesktopRequest::SrAssertSpeech {
                expected: String::new(),
                timeout: None,
                socket: None,
            },
            DesktopRequest::RemoteViewStart {
                session: String::new(),
                provider: None,
                server_endpoint: String::new(),
                access_token: None,
                web_client_url: None,
            },
            DesktopRequest::RemoteViewStop {
                session: String::new(),
            },
            DesktopRequest::RemoteViewStatus {
                session: String::new(),
            },
        ];

        let names: Vec<&str> = requests.iter().map(|r| r.mcp_tool_name()).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            names.len(),
            unique.len(),
            "MCP tool names must be unique, got: {:?}",
            names
        );
    }

    #[test]
    fn test_cli_equivalent_contains_subcommand() {
        let req = DesktopRequest::GetTree {
            app: Some("Firefox".into()),
            max_depth: Some(5),
        };
        let cli = req.cli_equivalent();
        assert!(cli.contains("tree"));
        assert!(cli.contains("--json"));
        assert!(cli.contains("--app Firefox"));
        assert!(cli.contains("--max-depth 5"));
    }

    #[test]
    fn test_camel_case_tag_in_json() {
        let req = DesktopRequest::GetTree {
            app: None,
            max_depth: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(
            json.contains("\"command\":\"getTree\""),
            "expected camelCase tag, got: {}",
            json
        );
    }

    #[test]
    fn test_deserialization_from_mcp_input() {
        // Simulate what an MCP tool call would send.
        let json = r#"{"command":"click","x":150.5,"y":200.0}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Click {
                x,
                y,
                button,
                modifiers,
                motion,
            } => {
                assert!((x - 150.5).abs() < f64::EPSILON);
                assert!((y - 200.0).abs() < f64::EPSILON);
                assert!(button.is_none());
                assert!(motion.is_none());
                assert!(modifiers.is_none());
            }
            _ => panic!("expected Click variant"),
        }
    }

    #[test]
    fn test_list_apps_no_fields() {
        let json = r#"{"command":"listApps"}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        assert!(matches!(req, DesktopRequest::ListApps));
    }

    /// Verify all spec tools (17 original + 7 SR) are represented.
    #[test]
    fn test_all_spec_tools_present() {
        let expected_tools = [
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

        // Build one request per variant and collect tool names.
        let requests = vec![
            DesktopRequest::GetTree {
                app: None,
                max_depth: None,
            },
            DesktopRequest::FindElements {
                role: None,
                name: None,
                state: None,
                app: None,
            },
            DesktopRequest::GetElement {
                path: String::new(),
            },
            DesktopRequest::GetText {
                path: String::new(),
            },
            DesktopRequest::DoAction {
                path: String::new(),
                action: String::new(),
                value: None,
            },
            DesktopRequest::Focus {
                path: String::new(),
            },
            DesktopRequest::Type {
                text: String::new(),
                cadence: None,
            },
            DesktopRequest::Key { key: String::new() },
            DesktopRequest::Click {
                x: 0.0,
                y: 0.0,
                button: None,
                modifiers: None,
                motion: None,
            },
            DesktopRequest::Scroll {
                x: None,
                y: None,
                direction: String::new(),
                amount: 0,
            },
            DesktopRequest::Drag {
                from: [0.0, 0.0],
                to: [0.0, 0.0],
                motion: None,
            },
            DesktopRequest::RunScript {
                script: String::new(),
            },
            DesktopRequest::Launch {
                program: String::new(),
                args: None,
            },
            DesktopRequest::ListApps,
            DesktopRequest::Wait {
                condition: String::new(),
                timeout: None,
            },
            DesktopRequest::Screenshot {
                app: None,
                region: None,
            },
            DesktopRequest::Ocr {
                region: None,
                app: None,
            },
            DesktopRequest::SrStart { socket: None },
            DesktopRequest::SrStop { socket: None },
            DesktopRequest::SrGetSpeech {
                kind: None,
                socket: None,
            },
            DesktopRequest::SrLastUtterance { socket: None },
            DesktopRequest::SrNavigate {
                direction: "next".into(),
                app: None,
            },
            DesktopRequest::SrSpeakElement {
                path: String::new(),
                app: None,
            },
            DesktopRequest::SrAssertSpeech {
                expected: String::new(),
                timeout: None,
                socket: None,
            },
            DesktopRequest::RemoteViewStart {
                session: String::new(),
                provider: None,
                server_endpoint: String::new(),
                access_token: None,
                web_client_url: None,
            },
            DesktopRequest::RemoteViewStop {
                session: String::new(),
            },
            DesktopRequest::RemoteViewStatus {
                session: String::new(),
            },
        ];

        let actual_names: Vec<&str> = requests.iter().map(|r| r.mcp_tool_name()).collect();

        for tool in &expected_tools {
            assert!(actual_names.contains(tool), "missing spec tool: {}", tool);
        }
    }

    // ---------------------------------------------------------------
    // Computer-Use M8.a (Phase D) — cadence/motion wire fields.
    //
    // The deserialization tests below verify that:
    //
    // 1. Existing clients that don't send `cadence`/`motion` continue
    //    to work (backward compatibility — `#[serde(default)]` on the
    //    new fields).
    // 2. The wire shape accepts JSON that mirrors the spec — a bare
    //    `preset` string, a full overrides object, and the
    //    backend-strictness hint.
    // ---------------------------------------------------------------

    #[test]
    fn test_type_request_backward_compat_without_cadence() {
        // Pre-M8.a clients send just `{ "command": "type", "text": ... }`;
        // the new `cadence` field is `#[serde(default)]` so this must
        // still deserialize.
        let json = r#"{"command":"type","text":"hello"}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Type { text, cadence } => {
                assert_eq!(text, "hello");
                assert!(cadence.is_none(), "missing field must deserialize to None");
            }
            _ => panic!("expected Type variant"),
        }
    }

    #[test]
    fn test_type_request_with_cadence_preset() {
        // The simplest cadence is a single preset selector.
        let json = r#"{"command":"type","text":"hi","cadence":{"preset":"texting"}}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Type {
                text,
                cadence: Some(c),
            } => {
                assert_eq!(text, "hi");
                assert_eq!(
                    c.preset,
                    Some(crate::desktop_cadence::TypingPreset::Texting)
                );
                assert!(c.target_wpm.is_none());
            }
            _ => panic!("expected Type variant with cadence"),
        }
    }

    #[test]
    fn test_type_request_with_cadence_overrides_and_backend() {
        // The full wire shape: preset, overrides, and the backend hint.
        let json = r#"{"command":"type","text":"hi","cadence":{"preset":"quick","target_wpm":120.0,"backend":"best_effort"}}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Type {
                cadence: Some(c), ..
            } => {
                assert_eq!(c.preset, Some(crate::desktop_cadence::TypingPreset::Quick));
                assert_eq!(c.target_wpm, Some(120.0));
                assert_eq!(
                    c.backend,
                    Some(crate::desktop_cadence::TypingBackend::BestEffort)
                );
            }
            _ => panic!("expected Type variant with cadence"),
        }
    }

    #[test]
    fn test_click_request_backward_compat_without_motion() {
        // Backward compat: pre-M8.a click without `motion`.
        let json = r#"{"command":"click","x":10.0,"y":20.0}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Click { motion, .. } => {
                assert!(motion.is_none());
            }
            _ => panic!("expected Click variant"),
        }
    }

    #[test]
    fn test_click_request_with_motion() {
        let json = r#"{"command":"click","x":10.0,"y":20.0,"motion":{"preset":"careful","duration_ms":[500,1200]}}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Click {
                motion: Some(m), ..
            } => {
                assert_eq!(m.preset, Some(crate::desktop_cadence::MousePreset::Careful));
                assert_eq!(m.duration_ms, Some((500, 1200)));
            }
            _ => panic!("expected Click variant with motion"),
        }
    }

    #[test]
    fn test_drag_request_backward_compat_without_motion() {
        let json = r#"{"command":"drag","from":[0.0,0.0],"to":[100.0,100.0]}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Drag { motion, .. } => {
                assert!(motion.is_none());
            }
            _ => panic!("expected Drag variant"),
        }
    }

    #[test]
    fn test_drag_request_with_motion() {
        let json =
            r#"{"command":"drag","from":[0.0,0.0],"to":[100.0,100.0],"motion":{"curve":"linear"}}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        match req {
            DesktopRequest::Drag {
                motion: Some(m), ..
            } => {
                assert_eq!(m.curve, Some(crate::desktop_cadence::MouseCurve::Linear));
            }
            _ => panic!("expected Drag variant with motion"),
        }
    }

    #[test]
    fn test_cadence_motion_round_trip_through_request() {
        // End-to-end: a populated cadence+motion request must round-trip
        // through JSON without losing any field. This guards against
        // accidental `skip_serializing_if` drift on either the request
        // type or the cadence/motion structs.
        use crate::desktop_cadence::{
            MouseCurve, MouseMotionOpts, MousePreset, TypingBackend, TypingCadenceOpts,
            TypingPreset,
        };

        let requests = vec![
            DesktopRequest::Type {
                text: "hi".into(),
                cadence: Some(TypingCadenceOpts {
                    preset: Some(TypingPreset::Careful),
                    target_wpm: Some(40.0),
                    jitter: Some(0.1),
                    typo_rate: Some(0.0),
                    punctuation_pause_ms: Some((100, 200)),
                    inter_word_pause_ms: Some((50, 150)),
                    backend: Some(TypingBackend::Strict),
                }),
            },
            DesktopRequest::Click {
                x: 1.0,
                y: 2.0,
                button: None,
                modifiers: None,
                motion: Some(MouseMotionOpts {
                    preset: Some(MousePreset::Quick),
                    curve: Some(MouseCurve::Bezier),
                    duration_ms: Some((150, 350)),
                    overshoot_rate: Some(0.02),
                    overshoot_max_px: Some(10),
                    endpoint_jitter_px: Some(1),
                }),
            },
            DesktopRequest::Drag {
                from: [0.0, 0.0],
                to: [1.0, 1.0],
                motion: Some(MouseMotionOpts {
                    preset: Some(MousePreset::Default),
                    ..Default::default()
                }),
            },
        ];
        for req in &requests {
            let json = serde_json::to_string(req).unwrap();
            let parsed: DesktopRequest = serde_json::from_str(&json).unwrap();
            assert_eq!(req, &parsed, "round-trip failed for {}", json);
        }
    }

    #[test]
    fn test_type_request_serializes_without_cadence_when_none() {
        // The new field is `#[serde(default, skip_serializing_if = ...)]`
        // — when `None` it must not appear in the JSON, preserving the
        // exact pre-M8.a wire shape.
        let req = DesktopRequest::Type {
            text: "hi".into(),
            cadence: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("cadence"), "json: {}", json);
        assert!(json.contains("\"type\""), "json: {}", json);
    }

    // ---------------------------------------------------------------
    // Computer-Use M2.e — the session-scoped remote-view requests.
    // ---------------------------------------------------------------

    /// The session key is not optional *in the type*, so a wire payload that
    /// omits it cannot deserialize into any of the three. This is the first of
    /// the two places the "no ambient surface" guarantee is held — the second
    /// is `mcp_tools::mcp_input_to_request`, which additionally refuses a blank
    /// one. Making `session` an `Option` here is the mutation that turns this
    /// red.
    #[test]
    fn a_remote_view_request_cannot_be_built_without_a_session() {
        for json in [
            r#"{"command":"remoteViewStart","server_endpoint":"relay:21116"}"#,
            r#"{"command":"remoteViewStop"}"#,
            r#"{"command":"remoteViewStatus"}"#,
        ] {
            let parsed: Result<DesktopRequest, _> = serde_json::from_str(json);
            let err = parsed.expect_err(
                "a remote-view request that names no session must not deserialize; \
                 an unowned surface is the shape Interactive-Login-Requests M6 retired",
            );
            assert!(
                err.to_string().contains("session"),
                "the refusal must name the missing key, got {err} for {json}"
            );
        }
    }

    /// `server_endpoint` is required too: a host with nothing to relay through
    /// is not a startable surface, and the CLI flag has no default either.
    #[test]
    fn remote_view_start_requires_its_relay_endpoint() {
        let parsed: Result<DesktopRequest, _> =
            serde_json::from_str(r#"{"command":"remoteViewStart","session":"d-1"}"#);
        assert!(parsed.is_err(), "got {parsed:?}");
    }

    /// The minimal `start` payload: session plus endpoint, provider defaulted.
    #[test]
    fn remote_view_start_defaults_its_provider_without_dropping_the_session() {
        let json =
            r#"{"command":"remoteViewStart","session":"d-1","server_endpoint":"relay:21116"}"#;
        let req: DesktopRequest = serde_json::from_str(json).unwrap();
        assert_eq!(
            req,
            DesktopRequest::RemoteViewStart {
                session: "d-1".into(),
                provider: None,
                server_endpoint: "relay:21116".into(),
                access_token: None,
                web_client_url: None,
            }
        );
    }

    /// Both providers are expressible, which is the whole reason these three
    /// belong in the cross-platform vocabulary at all: `wayvnc` is the Linux
    /// arm, so a remote-view request is not a macOS-only verb wearing a shared
    /// enum's clothes.
    #[test]
    fn both_providers_are_expressible_over_the_wire() {
        use crate::remote_view::RemoteViewProvider;
        for (token, expected) in [
            ("rustdesk", RemoteViewProvider::Rustdesk),
            ("wayvnc", RemoteViewProvider::Wayvnc),
        ] {
            let json = format!(
                r#"{{"command":"remoteViewStart","session":"d-1","provider":"{token}","server_endpoint":"relay:21116"}}"#
            );
            match serde_json::from_str::<DesktopRequest>(&json).unwrap() {
                DesktopRequest::RemoteViewStart { provider, .. } => {
                    assert_eq!(provider, Some(expected))
                }
                other => panic!("expected RemoteViewStart, got {other:?}"),
            }
        }
    }

    /// The CLI hint names the *session-scoped* verb. `ah desktop remote-view`
    /// is the retired global surface; printing that spelling would be telling a
    /// caller to run a command that does not exist and must never exist again.
    #[test]
    fn the_remote_view_cli_equivalents_are_session_scoped() {
        let start = DesktopRequest::RemoteViewStart {
            session: "d-1".into(),
            provider: Some(crate::remote_view::RemoteViewProvider::Wayvnc),
            server_endpoint: "127.0.0.1:5900".into(),
            access_token: Some("hunter2".into()),
            web_client_url: None,
        }
        .cli_equivalent();
        assert!(
            start.contains("ah desktop session remote-view start"),
            "{start}"
        );
        assert!(start.contains("--session d-1"), "{start}");
        assert!(start.contains("--provider wayvnc"), "{start}");
        assert!(
            !start.contains("hunter2"),
            "the access token must not be echoed into a command line: {start}"
        );

        for (req, verb) in [
            (
                DesktopRequest::RemoteViewStop {
                    session: "d-2".into(),
                },
                "stop",
            ),
            (
                DesktopRequest::RemoteViewStatus {
                    session: "d-2".into(),
                },
                "status",
            ),
        ] {
            let cli = req.cli_equivalent();
            assert_eq!(
                cli,
                format!("ah desktop session remote-view {verb} --session d-2 --json")
            );
        }
    }

    #[test]
    fn test_click_request_serializes_without_motion_when_none() {
        let req = DesktopRequest::Click {
            x: 0.0,
            y: 0.0,
            button: None,
            modifiers: None,
            motion: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("motion"), "json: {}", json);
    }
}
