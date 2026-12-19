// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading and driving another application's window through the macOS
//! accessibility API, for SAC-M9's real-application Cursor and Antigravity
//! tests.
//!
//! Cursor 3.35.4's release build refuses to start with
//! `--remote-debugging-port` ("Release builds don't allow debugger
//! switches"), so the test reads the window the way an assistive
//! application does, and types the way one does:
//!
//! - the application's accessibility tree (`AXUIElement`,
//!   <https://developer.apple.com/documentation/applicationservices/axuielement_h>),
//!   which Electron's Chromium builds once a client sets
//!   `AXManualAccessibility` on the application
//!   (<https://github.com/electron/electron/pull/10305>); Chromium exposes
//!   each element's DOM classes as `AXDOMClassList`;
//! - keystrokes posted to the application's process only
//!   (`CGEventPostToPid`,
//!   <https://developer.apple.com/documentation/coregraphics/cgevent/posttopid(_:)>),
//!   never to whichever application is frontmost.
//!
//! The process that runs the test needs the Accessibility permission
//! (`AXIsProcessTrusted`); [`is_trusted`] tells.

use core_foundation::array::CFArray;
use core_foundation::base::{CFGetTypeID, CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use std::ffi::{c_ulong, c_void};

type AXUIElementRef = *const c_void;
/// `AXError`: `kAXErrorSuccess` is 0, every other value a failure.
type AXError = i32;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state: i32) -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(source: CFTypeRef, key: u16, down: bool) -> CFTypeRef;
    fn CGEventKeyboardSetUnicodeString(event: CFTypeRef, length: c_ulong, string: *const u16);
    fn CGEventSetFlags(event: CFTypeRef, flags: u64);
    fn CGEventPostToPid(pid: i32, event: CFTypeRef);
    fn CGSessionCopyCurrentDictionary() -> CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
}

/// `kCGEventSourceStatePrivate`: events with a state of their own, not the
/// keyboard's (a modifier the user holds does not leak into them).
const EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
/// `kCGEventFlagMaskCommand`.
pub const FLAG_COMMAND: u64 = 0x0010_0000;
/// Virtual key codes (`HIToolbox/Events.h`): `kVK_ANSI_A`, `kVK_Delete`
/// (backspace), `kVK_Escape`, `kVK_Return`, `kVK_DownArrow`.
pub const KEY_A: u16 = 0x00;
pub const KEY_DELETE: u16 = 0x33;
pub const KEY_ESCAPE: u16 = 0x35;
pub const KEY_RETURN: u16 = 0x24;
pub const KEY_DOWN: u16 = 0x7D;

/// Whether this process may read and drive other applications' windows.
pub fn is_trusted() -> bool {
    // SAFETY: no arguments; reads this process's TCC state.
    unsafe { AXIsProcessTrusted() }
}

/// Whether the console session's screen is locked
/// (`CGSSessionScreenIsLocked` in `CGSessionCopyCurrentDictionary`,
/// <https://developer.apple.com/documentation/coregraphics/1454119-cgsessioncopycurrentdictionary>);
/// `None` when this process has no window-server session. While it is
/// locked, an application's windows are not exposed to accessibility
/// (measured with Antigravity 2.41.3 on 2026-12-18: its `AXMainWindow`
/// answered as the application element, with no window content below it,
/// while its window was on screen behind the lock), so a test that reads a
/// window refuses to start.
pub fn screen_is_locked() -> Option<bool> {
    // SAFETY: returns a new dictionary (create rule) or null.
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    if raw.is_null() {
        return None;
    }
    // SAFETY: a non-null reference we own, released on drop.
    let session = unsafe { CFType::wrap_under_create_rule(raw) };
    let key = CFString::new("CGSSessionScreenIsLocked");
    // SAFETY: both references are live; the value follows the get rule.
    let value = unsafe { CFDictionaryGetValue(session.as_CFTypeRef(), key.as_CFTypeRef()) };
    if value.is_null() {
        return Some(false);
    }
    // SAFETY: retained here (get rule) while `session` keeps it alive.
    let value = unsafe { CFType::wrap_under_get_rule(value) };
    Some(value.downcast::<CFBoolean>().is_some_and(bool::from))
}

/// One accessibility element of another application.
#[derive(Clone)]
pub struct Element(CFType);

impl std::fmt::Debug for Element {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AXUIElement")
    }
}

impl Element {
    /// The application element of process `pid`.
    pub fn application(pid: u32) -> Option<Self> {
        let pid = i32::try_from(pid).ok()?;
        // SAFETY: returns a new reference (create rule) or null.
        let raw = unsafe { AXUIElementCreateApplication(pid) };
        // SAFETY: a non-null reference we own.
        (!raw.is_null()).then(|| Self(unsafe { CFType::wrap_under_create_rule(raw) }))
    }

    fn raw(&self) -> AXUIElementRef {
        self.0.as_CFTypeRef()
    }

    fn attribute(&self, name: &str) -> Option<CFType> {
        let name = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: `value` receives a new reference (copy rule) on success.
        let error = unsafe {
            AXUIElementCopyAttributeValue(self.raw(), name.as_concrete_TypeRef(), &mut value)
        };
        // SAFETY: a non-null reference we own.
        (error == 0 && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
    }

    /// An attribute as text: a string, a number, a boolean, or an array of
    /// them joined with spaces; empty when absent or of another type.
    pub fn text(&self, name: &str) -> String {
        self.attribute(name).map(|value| text_of(&value)).unwrap_or_default()
    }

    /// The element's children (`AXChildren`).
    pub fn children(&self) -> Vec<Element> {
        self.elements("AXChildren")
    }

    /// The element's parent (`AXParent`).
    pub fn parent(&self) -> Option<Element> {
        let value = self.attribute("AXParent")?;
        // SAFETY: reads the type of a live reference.
        (unsafe { CFGetTypeID(value.as_CFTypeRef()) == AXUIElementGetTypeID() })
            .then_some(Element(value))
    }

    fn elements(&self, name: &str) -> Vec<Element> {
        let Some(array) = self
            .attribute(name)
            .and_then(|value| value.downcast::<CFArray<*const c_void>>())
        else {
            return Vec::new();
        };
        array
            .iter()
            .filter(|item| {
                // SAFETY: each item is a live reference held by the array.
                !item.is_null() && unsafe { CFGetTypeID(**item) == AXUIElementGetTypeID() }
            })
            // SAFETY: retained here (get rule), so it outlives the array.
            .map(|item| Element(unsafe { CFType::wrap_under_get_rule(*item) }))
            .collect()
    }

    /// Set a boolean attribute (`AXManualAccessibility`, `AXFocused`).
    pub fn set_bool(&self, name: &str, value: bool) -> Result<(), AXError> {
        let name = CFString::new(name);
        let value = if value {
            CFBoolean::true_value()
        } else {
            CFBoolean::false_value()
        };
        // SAFETY: both references are live for the call.
        let error = unsafe {
            AXUIElementSetAttributeValue(
                self.raw(),
                name.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            )
        };
        if error == 0 { Ok(()) } else { Err(error) }
    }

    /// Perform `AXPress` (a click without the pointer).
    pub fn press(&self) -> Result<(), AXError> {
        let action = CFString::new("AXPress");
        // SAFETY: both references are live for the call.
        let error = unsafe { AXUIElementPerformAction(self.raw(), action.as_concrete_TypeRef()) };
        if error == 0 { Ok(()) } else { Err(error) }
    }
}

fn text_of(value: &CFType) -> String {
    if let Some(text) = value.downcast::<CFString>() {
        return text.to_string();
    }
    if let Some(number) = value.downcast::<CFNumber>() {
        return number.to_i64().map(|n| n.to_string()).unwrap_or_default();
    }
    if let Some(boolean) = value.downcast::<CFBoolean>() {
        return bool::from(boolean).to_string();
    }
    if let Some(array) = value.downcast::<CFArray<*const c_void>>() {
        return array
            .iter()
            .filter(|item| !item.is_null())
            // SAFETY: retained for the conversion (get rule).
            .map(|item| text_of(&unsafe { CFType::wrap_under_get_rule(*item) }))
            .collect::<Vec<_>>()
            .join(" ");
    }
    String::new()
}

/// One element of a tree walk, with the attributes the test reads.
#[derive(Clone, Debug)]
pub struct Node {
    pub depth: usize,
    pub role: String,
    pub subrole: String,
    pub title: String,
    pub value: String,
    pub description: String,
    /// `AXDOMClassList`, space-separated.
    pub classes: String,
    /// The DOM `id` of the element and of each of its ancestors that has
    /// one (`AXDOMIdentifier`), outermost first.
    pub dom_ids: Vec<String>,
    /// The description of the nearest enclosing `AXApplicationGroup` (a
    /// labelled group of a list: "User", "1 Workspaces", …).
    pub group: String,
    pub element: Element,
}

impl Node {
    /// Whether the element's DOM classes include `class`.
    pub fn has_class(&self, class: &str) -> bool {
        self.classes.split_whitespace().any(|c| c == class)
    }

    /// The node as one log line.
    pub fn line(&self) -> String {
        format!(
            "{:indent$}{}/{} title={:?} value={:?} description={:?} group={:?} classes={:?}",
            "",
            self.role,
            self.subrole,
            self.title,
            truncate(&self.value, 160),
            truncate(&self.description, 120),
            self.group,
            truncate(&self.classes, 80),
            indent = self.depth
        )
    }
}

fn truncate(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Every element under `root`, depth first, up to `max_nodes` elements and
/// `max_depth` levels.
pub fn walk(root: &Element, max_nodes: usize, max_depth: usize) -> Vec<Node> {
    #[allow(clippy::too_many_arguments)]
    fn visit(
        element: &Element,
        depth: usize,
        group: &str,
        ids: &[String],
        max_nodes: usize,
        max_depth: usize,
        out: &mut Vec<Node>,
    ) {
        if out.len() >= max_nodes {
            return;
        }
        let mut dom_ids = ids.to_vec();
        let id = element.text("AXDOMIdentifier");
        if !id.is_empty() {
            dom_ids.push(id);
        }
        let node = Node {
            depth,
            role: element.text("AXRole"),
            subrole: element.text("AXSubrole"),
            title: element.text("AXTitle"),
            value: element.text("AXValue"),
            description: element.text("AXDescription"),
            classes: element.text("AXDOMClassList"),
            dom_ids,
            group: group.to_string(),
            element: element.clone(),
        };
        let inner_group = if node.subrole == "AXApplicationGroup" {
            node.description.clone()
        } else {
            group.to_string()
        };
        let ids = node.dom_ids.clone();
        out.push(node);
        if depth >= max_depth {
            return;
        }
        for child in element.children() {
            visit(
                &child,
                depth + 1,
                &inner_group,
                &ids,
                max_nodes,
                max_depth,
                out,
            );
        }
    }
    let mut out = Vec::new();
    visit(root, 0, "", &[], max_nodes, max_depth, &mut out);
    out
}

/// Post one key press (down and up) with `flags` to process `pid` only,
/// carrying `unit` as its text when given.
fn post_key_event(pid: u32, key: u16, flags: u64, unit: Option<u16>) {
    let Ok(pid) = i32::try_from(pid) else { return };
    // SAFETY: a new reference or null; a null source is allowed below.
    let source = unsafe { CGEventSourceCreate(EVENT_SOURCE_STATE_PRIVATE) };
    // SAFETY: owned (create rule) when non-null, released on drop.
    let source = (!source.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(source) });
    let source_ref = source.as_ref().map_or(std::ptr::null(), |s| s.as_CFTypeRef());
    for down in [true, false] {
        // SAFETY: a new event (create rule) or null.
        let event = unsafe { CGEventCreateKeyboardEvent(source_ref, key, down) };
        if event.is_null() {
            continue;
        }
        // SAFETY: owned, released on drop after it is posted.
        let event = unsafe { CFType::wrap_under_create_rule(event) };
        // SAFETY: the event is live; `unit` outlives the call.
        unsafe {
            if let Some(unit) = unit {
                CGEventKeyboardSetUnicodeString(event.as_CFTypeRef(), 1, &unit);
            }
            CGEventSetFlags(event.as_CFTypeRef(), flags);
            CGEventPostToPid(pid, event.as_CFTypeRef());
        }
    }
}

/// Type `text` into process `pid`'s focused element, one UTF-16 unit per
/// key event.
pub fn type_text(pid: u32, text: &str) {
    for unit in text.encode_utf16() {
        post_key_event(pid, 0, 0, Some(unit));
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
}

/// Press `key` with `flags` in process `pid`.
pub fn press_key(pid: u32, key: u16, flags: u64) {
    post_key_event(pid, key, flags, None);
    std::thread::sleep(std::time::Duration::from_millis(100));
}
