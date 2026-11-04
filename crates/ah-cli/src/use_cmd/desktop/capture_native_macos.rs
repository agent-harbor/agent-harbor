// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native macOS reader of `ah desktop snapshot` (SDS15): the AX API
//! through [`super::macos_substrate`], and window capture protection through
//! CoreGraphics' window list.
//!
//! **Not yet compiled or run** (milestone SDS15, Outstanding Tasks): it was
//! written on a Linux host with no macOS toolchain, so it sits behind the
//! `native-desktop-snapshot` feature, off by default, until a macOS run
//! verifies it. Until then `ah desktop snapshot` on macOS needs `--substrate
//! guiassert`.
//!
//! What it reads: the focused window from `AXFocused` over every running
//! application's windows, the application's AX tree (the window whose title
//! matches is the snapshot), the bundle id as the application identity, and
//! `kCGWindowSharingState` (`NSWindow.sharingType`: `none` means the window
//! opted out of capture) as capture protection. It takes no pixels yet, so a
//! window without accessible text gets no OCR fallback here.
//!
//! AX roles are translated to GuiAssert's contract vocabulary, the one the
//! building block's rules are written against; an `AXSecureTextField`
//! (`password text` after `normalize_role_with_subrole`) becomes a
//! `text-field` with the `protected` state, as GuiAssert reports it (C3).
//!
//! CGWindowListCopyWindowInfo:
//! <https://developer.apple.com/documentation/coregraphics/1455137-cgwindowlistcopywindowinfo>;
//! kCGWindowSharingState:
//! <https://developer.apple.com/documentation/coregraphics/kcgwindowsharingstate>.

use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use ah_domain_types::desktop_protocol::AccessibilityNode;
use ah_screen_activity::snapshot::{
    CapturedFrame, OcrText, RedactedFrame, SnapshotSource, SourceError,
};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;

use super::macos_substrate as ax;

/// `kCGWindowListOptionOnScreenOnly`.
const ON_SCREEN_ONLY: u32 = 1 << 0;
/// `kCGNullWindowID`.
const NULL_WINDOW: u32 = 0;
/// `kCGWindowSharingNone`.
const SHARING_NONE: i64 = 0;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFArrayRef;
}

fn failed(e: impl std::fmt::Display) -> SourceError {
    SourceError::Failed(e.to_string())
}

/// The window id this reader gives a window: its application and title (AX
/// has no stable cross-call window id).
fn window_id(app: &str, title: &str) -> String {
    format!("{app}\u{1f}{title}")
}

/// AT-SPI-style roles (`macos_substrate`'s) to GuiAssert's contract roles.
fn contract_role(role: &str) -> (&'static str, bool) {
    match role {
        "password text" => ("text-field", true),
        "frame" => ("window", false),
        "text" | "entry" => ("text-field", false),
        "combo box" => ("combo-box", false),
        "label" => ("label", false),
        "push button" => ("button", false),
        "dialog" => ("dialog", false),
        "link" => ("link", false),
        _ => ("other", false),
    }
}

fn to_contract(node: &AccessibilityNode) -> Node {
    let (role, secure) = contract_role(&node.role);
    let mut states = node.states.clone();
    if secure {
        states.push("protected".into());
    }
    Node {
        path: node.path.clone(),
        role: role.to_string(),
        native_role: node.role.clone(),
        name: (!node.name.is_empty()).then(|| node.name.clone()),
        // C3: a secure field's value is never carried.
        value: if secure { None } else { node.value.clone() },
        text: if secure { None } else { node.text.clone() },
        description: None,
        bounds: node.bounds.map(|[x, y, w, h]| {
            [
                x.floor() as i64,
                y.floor() as i64,
                w.ceil() as i64,
                h.ceil() as i64,
            ]
        }),
        states,
        actions: node.actions.clone(),
        child_count: node.children.len() as i64,
        children: node.children.iter().map(to_contract).collect(),
    }
}

/// The AX reader.
pub struct MacSnapshotSource {
    /// Bundle ids by application name, read once per snapshot.
    apps: Vec<ax::RunningApp>,
}

impl MacSnapshotSource {
    /// A reader; fails when this process lacks the Accessibility privilege.
    pub fn new() -> anyhow::Result<Self> {
        ax::ensure_trusted()?;
        Ok(Self { apps: Vec::new() })
    }

    fn app(&self, name: &str) -> Option<&ax::RunningApp> {
        self.apps.iter().find(|a| a.name == name)
    }
}

impl SnapshotSource for MacSnapshotSource {
    fn windows(&mut self) -> Result<Vec<Window>, SourceError> {
        self.apps = ax::list_running_apps().map_err(failed)?;
        let infos = ax::list_windows(None).map_err(failed)?;
        // AX gives no stacking order; the focused window is listed first, so
        // the building block never treats another window as in front of it.
        let mut windows: Vec<Window> = infos
            .into_iter()
            .map(|info| {
                let app = self.app(&info.app);
                Window {
                    id: window_id(&info.app, &info.title),
                    pid: app.map(|a| i64::from(a.pid)).unwrap_or(0),
                    app: info.app.clone(),
                    app_id: app.and_then(|a| a.bundle_id.clone()),
                    title: (!info.title.is_empty()).then(|| info.title.clone()),
                    document: info.document.clone(),
                    bounds: info
                        .bounds
                        .map(|[x, y, w, h]| [x as i64, y as i64, w as i64, h as i64])
                        .unwrap_or([0, 0, 0, 0]),
                    display: None,
                    layer: 0,
                    on_screen: true,
                    focused: info.focused,
                    minimized: false,
                }
            })
            .collect();
        windows.sort_by_key(|w| !w.focused);
        Ok(windows)
    }

    fn window_tree(&mut self, window: &Window, max_nodes: u32) -> Result<TreeData, SourceError> {
        let tree = ax::desktop_tree(Some(&window.app), 64).map_err(failed)?;
        let title = window.title.clone().unwrap_or_default();
        // The window node whose name is the title; without one the window
        // cannot be told apart from its siblings, which is an unknown state.
        let found =
            tree.children.iter().find(|c| c.role == "frame" && c.name == title).ok_or_else(
                || SourceError::Failed("the window is not in its application's tree".into()),
            )?;
        let root = to_contract(found);
        let count = count_nodes(&root);
        Ok(TreeData {
            root,
            node_count: count as i64,
            truncated: count > max_nodes as usize,
        })
    }

    fn capture_window(&mut self, _window: &Window) -> Result<CapturedFrame, SourceError> {
        Err(SourceError::Unsupported(
            "the native macOS reader takes no pixels yet".into(),
        ))
    }

    fn capture_display(&mut self) -> Result<CapturedFrame, SourceError> {
        Err(SourceError::Unsupported(
            "the native macOS reader takes no pixels yet".into(),
        ))
    }

    fn ocr(&mut self, _frame: &RedactedFrame) -> Result<OcrText, SourceError> {
        Err(SourceError::Unsupported(
            "the native macOS reader has no OCR".into(),
        ))
    }

    fn capture_protected(&mut self, window: &Window) -> Option<bool> {
        // SAFETY: CGWindowListCopyWindowInfo returns a +1 CFArray of
        // CFDictionaries (or NULL), owned by the wrapper from here on.
        let raw = unsafe { CGWindowListCopyWindowInfo(ON_SCREEN_ONLY, NULL_WINDOW) };
        if raw.is_null() {
            return None;
        }
        let list: CFArray<CFDictionary<CFString, CFType>> =
            unsafe { CFArray::wrap_under_create_rule(raw) };
        let key = |k: &'static str| CFString::from_static_string(k);
        let title = window.title.clone().unwrap_or_default();
        let mut matched = None;
        for entry in list.iter() {
            let pid = entry
                .find(key("kCGWindowOwnerPID"))
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_i64());
            let name = entry
                .find(key("kCGWindowName"))
                .and_then(|v| v.downcast::<CFString>())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if pid != Some(window.pid) || name != title {
                continue;
            }
            let sharing = entry
                .find(key("kCGWindowSharingState"))
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_i64());
            // An entry without the key, or two entries that disagree, is
            // an unknown state.
            let protected = sharing.map(|s| s == SHARING_NONE)?;
            match matched {
                None => matched = Some(protected),
                Some(previous) if previous != protected => return None,
                Some(_) => {}
            }
        }
        matched
    }

    fn identities(&mut self, window: &Window) -> Vec<String> {
        ah_screen_activity::snapshot::default_identities(window)
    }
}

fn count_nodes(node: &Node) -> usize {
    1 + node.children.iter().map(count_nodes).sum::<usize>()
}
