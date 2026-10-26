// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS computer-use substrate, driving the **local** login session.
//!
//! Unlike the Linux substrate — which bootstraps a nested sway compositor and a
//! private AT-SPI bus so automation never touches the user's desktop — macOS has
//! no supported way to run a second, headless GUI login session for the same
//! user. The window server is per-session and the accessibility API only
//! addresses the session the process is attached to.
//!
//! So this substrate attaches to the session that is already running. That is a
//! deliberate trade-off, and the reason [`DesktopSessionBackend::Local`] is
//! opt-in: automation here moves the user's real cursor, types into whatever
//! holds focus, and reads the real accessibility tree.
//!
//! Everything routes through two OS frameworks:
//!
//! * **ApplicationServices / HIServices** — `AXUIElement*` for reading the
//!   accessibility tree and performing element actions.
//! * **CoreGraphics** — `CGEvent*` for synthesizing keyboard and pointer input.
//!
//! Both require the calling binary to hold the *Accessibility* privilege
//! (System Settings → Privacy & Security → Accessibility). [`ensure_trusted`]
//! turns a missing grant into an actionable error instead of a silent
//! empty tree, which is the failure mode this API is notorious for.

#![cfg(target_os = "macos")]

use ah_domain_types::desktop_protocol::AccessibilityNode;
use anyhow::{Context, Result, bail};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use std::ffi::c_void;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Raw framework bindings
// ---------------------------------------------------------------------------

/// Opaque `AXUIElementRef`.
pub type AXUIElementRef = *mut c_void;
/// Opaque `AXValueRef`.
type AXValueRef = *mut c_void;
/// `AXError`; `kAXErrorSuccess` is 0.
type AXError = i32;

const AX_ERROR_SUCCESS: AXError = 0;
const AX_ERROR_API_DISABLED: AXError = -25211;
const AX_ERROR_NOT_IMPLEMENTED: AXError = -25208;
const AX_ERROR_NO_VALUE: AXError = -25212;
const AX_ERROR_ATTRIBUTE_UNSUPPORTED: AXError = -25205;
/// `kAXErrorCannotComplete` — the target application did not answer in time.
/// Common for apps that are busy, launching, or (like Xcode) hosting a large
/// tree; it is transient and must not abort a whole-desktop walk.
const AX_ERROR_CANNOT_COMPLETE: AXError = -25204;
/// `kAXErrorInvalidUIElement` — the element went away mid-walk, which happens
/// routinely when the UI updates underneath us.
const AX_ERROR_INVALID_ELEMENT: AXError = -25202;
/// `kAXErrorFailure` — the accessibility server declined to answer for this
/// one attribute on this one element, with no reason given.
///
/// Measured on macOS 26.5: reading `AXTitle` off elements inside *VoiceOver
/// Utility*'s menu bar returns this, so a full-depth `ah desktop tree --app
/// "VoiceOver Utility"` aborted with `AXUIElementCopyAttributeValue(AXTitle)
/// failed with AXError -25200` while a `--max-depth 3` read of the same app
/// succeeded. An attribute the server refuses to produce is an *absent*
/// attribute as far as a tree walk is concerned -- exactly the reading the
/// name chain (`AXTitle` else `AXDescription` else `AXLabel`) already assumes
/// -- and one such element must not cost the caller the whole tree.
const AX_ERROR_FAILURE: AXError = -25200;

/// `AXValueType` discriminants we read.
const K_AX_VALUE_CG_POINT: u32 = 1;
const K_AX_VALUE_CG_SIZE: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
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
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXValueGetValue(value: AXValueRef, value_type: u32, out: *mut c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(
        source: *mut c_void,
        virtual_key: u16,
        key_down: bool,
    ) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(event: *mut c_void, length: usize, string: *const u16);
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
    fn CGEventCreateMouseEvent(
        source: *mut c_void,
        mouse_type: u32,
        position: CGPoint,
        button: u32,
    ) -> *mut c_void;
    fn CGEventCreateScrollWheelEvent(
        source: *mut c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        ...
    ) -> *mut c_void;
}

/// `kCGHIDEventTap` — post at the lowest level so the event reaches whichever
/// application owns focus, exactly as a physical device would.
const K_CG_HID_EVENT_TAP: u32 = 0;
/// `kCGEventSourceStateHIDSystemState`.
const K_CG_EVENT_SOURCE_HID_SYSTEM_STATE: i32 = 1;

// Mouse event types.
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;

/// `kCGScrollEventUnitLine`.
const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

// Modifier flag masks (`CGEventFlags`).
const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
// Control and Option together are VoiceOver's own modifier, so the two masks
// are reachable from `speech.rs`, whose `sr-navigate` combinations are asserted
// against this very parser rather than against a second copy of the table.
pub(super) const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
pub(super) const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 0x0010_0000;

// ---------------------------------------------------------------------------
// Permission handling
// ---------------------------------------------------------------------------

/// Whether this process holds the Accessibility privilege.
///
/// `prompt` controls whether macOS shows the system "grant access" dialog. We
/// pass `false` everywhere except the explicit `doctor` probe: a background
/// automation run should fail with a clear message, not block on a modal the
/// user may not be present to answer.
pub fn is_trusted(prompt: bool) -> bool {
    unsafe {
        let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
        let value = CFBoolean::from(prompt);
        let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);
        AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef() as *const c_void)
    }
}

/// Fail with an actionable message when the Accessibility grant is missing.
///
/// Without the grant the AX API does not error — it returns empty trees and
/// silently drops actions, which reads as "the app has no UI". Checking up
/// front converts that into a diagnosable failure.
pub fn ensure_trusted() -> Result<()> {
    if is_trusted(false) {
        return Ok(());
    }
    bail!(
        "macOS Accessibility permission is not granted to this binary.\n\
         Grant it in System Settings → Privacy & Security → Accessibility, \
         then re-run. When running from a terminal, the permission attaches to \
         the terminal application (or to `ah` itself if invoked directly).\n\
         Without it the accessibility tree reads as empty and input events are \
         silently discarded."
    )
}

// ---------------------------------------------------------------------------
// Safe AXUIElement wrapper
// ---------------------------------------------------------------------------

/// What a non-value answer from `AXUIElementCopyAttributeValue` means to a
/// tree walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttributeOutcome {
    /// The element does not carry this attribute, as far as the caller is
    /// concerned. The walk continues.
    Absent,
    /// The process is not allowed to use the accessibility API at all. Every
    /// subsequent read would fail the same way, so this is worth its own
    /// actionable message rather than a raw error number.
    ApiDisabled,
    /// An error nobody has classified. Propagated verbatim, on purpose: a new
    /// `AXError` should surface as a loud failure once rather than be silently
    /// folded into "absent" everywhere.
    Fatal,
}

/// Classify an `AXError` returned by `AXUIElementCopyAttributeValue`.
///
/// Separated from [`AxElement::attribute`] so the classification can be tested
/// without an accessibility server: every interesting case here is a *failure*
/// of a specific element in a specific application, which a unit test cannot
/// conjure and which is exactly what a tree walk has to survive.
fn classify_attribute_error(err: AXError) -> AttributeOutcome {
    match err {
        // A success with a null value is an attribute that exists but holds
        // nothing, which reads the same as not having it.
        AX_ERROR_SUCCESS
        | AX_ERROR_NO_VALUE
        | AX_ERROR_ATTRIBUTE_UNSUPPORTED
        | AX_ERROR_NOT_IMPLEMENTED
        // Treat "busy" and "element vanished" as absent rather than fatal:
        // a single unresponsive application must not fail a desktop-wide
        // query, and the caller can still see the rest of the tree.
        | AX_ERROR_CANNOT_COMPLETE
        | AX_ERROR_INVALID_ELEMENT
        // And likewise "the server declined to answer" -- see the comment on
        // AX_ERROR_FAILURE.
        | AX_ERROR_FAILURE => AttributeOutcome::Absent,
        AX_ERROR_API_DISABLED => AttributeOutcome::ApiDisabled,
        _ => AttributeOutcome::Fatal,
    }
}

/// An owned `AXUIElementRef`.
///
/// AX elements are CoreFoundation objects, so ownership follows CF rules: the
/// `Copy`-named constructors return +1 references that must be released.
pub struct AxElement(AXUIElementRef);

impl Drop for AxElement {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0 as CFTypeRef) };
        }
    }
}

impl AxElement {
    /// The system-wide element, the root for focus queries.
    pub fn system_wide() -> Self {
        Self(unsafe { AXUIElementCreateSystemWide() })
    }

    /// The application element for a process id.
    pub fn application(pid: i32) -> Self {
        Self(unsafe { AXUIElementCreateApplication(pid) })
    }

    fn from_raw(raw: AXUIElementRef) -> Self {
        Self(raw)
    }

    /// Read an attribute as a generic CF type.
    ///
    /// `Ok(None)` covers the several distinct "this element simply does not
    /// carry that attribute" errors, which are normal while walking a
    /// heterogeneous tree and must not abort the walk.
    fn attribute(&self, name: &str) -> Result<Option<CFType>> {
        let cf_name = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe {
            AXUIElementCopyAttributeValue(self.0, cf_name.as_concrete_TypeRef(), &mut value)
        };
        if err == AX_ERROR_SUCCESS && !value.is_null() {
            return Ok(Some(unsafe { CFType::wrap_under_create_rule(value) }));
        }
        match classify_attribute_error(err) {
            AttributeOutcome::Absent => Ok(None),
            AttributeOutcome::ApiDisabled => bail!(
                "the macOS Accessibility API is disabled for this process; \
                 grant Accessibility permission and retry"
            ),
            AttributeOutcome::Fatal => {
                bail!("AXUIElementCopyAttributeValue({name}) failed with AXError {err}")
            }
        }
    }

    /// Read a string-valued attribute.
    fn string_attribute(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .attribute(name)?
            .and_then(|value| value.downcast::<CFString>().map(|s| s.to_string())))
    }

    /// Read a bool-valued attribute.
    fn bool_attribute(&self, name: &str) -> Result<Option<bool>> {
        Ok(self
            .attribute(name)?
            .and_then(|value| value.downcast::<CFBoolean>().map(|b| b.into())))
    }

    /// Read an element-valued attribute.
    fn element_attribute(&self, name: &str) -> Result<Option<AxElement>> {
        match self.attribute(name)? {
            // The CFType owns a +1 reference; hand that reference to AxElement
            // rather than releasing it here.
            Some(value) => {
                let raw = value.as_CFTypeRef() as AXUIElementRef;
                std::mem::forget(value);
                Ok(Some(AxElement::from_raw(raw)))
            }
            None => Ok(None),
        }
    }

    /// Read the children of this element.
    fn children(&self) -> Result<Vec<AxElement>> {
        let Some(value) = self.attribute("AXChildren")? else {
            return Ok(Vec::new());
        };
        let Some(array) = value.downcast::<CFArray>() else {
            return Ok(Vec::new());
        };

        let mut children = Vec::with_capacity(array.len() as usize);
        for index in 0..array.len() {
            if let Some(item) = array.get(index) {
                let raw = *item as AXUIElementRef;
                if raw.is_null() {
                    continue;
                }
                // CFArray::get borrows; retain so the child outlives the array.
                unsafe { core_foundation::base::CFRetain(raw as CFTypeRef) };
                children.push(AxElement::from_raw(raw));
            }
        }
        Ok(children)
    }

    /// The application's windows.
    ///
    /// An application element exposes windows through `AXWindows`, which is
    /// distinct from `AXChildren` (that also carries menu bars and, for Finder,
    /// the desktop). Window verification must consult this attribute
    /// specifically, or it matches the wrong element.
    pub fn windows(&self) -> Result<Vec<AxElement>> {
        let Some(value) = self.attribute("AXWindows")? else {
            return Ok(Vec::new());
        };
        let Some(array) = value.downcast::<CFArray>() else {
            return Ok(Vec::new());
        };

        let mut windows = Vec::with_capacity(array.len() as usize);
        for index in 0..array.len() {
            if let Some(item) = array.get(index) {
                let raw = *item as AXUIElementRef;
                if raw.is_null() {
                    continue;
                }
                unsafe { core_foundation::base::CFRetain(raw as CFTypeRef) };
                windows.push(AxElement::from_raw(raw));
            }
        }
        Ok(windows)
    }

    /// The element's title, if it has one.
    pub fn title(&self) -> Result<Option<String>> {
        self.string_attribute("AXTitle")
    }

    /// The document this window represents, as a `file://` URL when the
    /// application publishes one.
    ///
    /// Editors (Cursor, VS Code, Xcode) set `AXDocument` to the open file or
    /// folder. It is the only *unambiguous* way to tell which workspace a
    /// window belongs to — titles collide whenever two branches share a
    /// directory basename.
    pub fn document(&self) -> Result<Option<String>> {
        self.string_attribute("AXDocument")
    }

    /// Read the element's screen bounds as `[x, y, width, height]`.
    fn bounds(&self) -> Result<Option<[f64; 4]>> {
        let (Some(position), Some(size)) =
            (self.attribute("AXPosition")?, self.attribute("AXSize")?)
        else {
            return Ok(None);
        };

        let mut point = CGPoint::default();
        let mut extent = CGSize::default();
        let got_point = unsafe {
            AXValueGetValue(
                position.as_CFTypeRef() as AXValueRef,
                K_AX_VALUE_CG_POINT,
                &mut point as *mut CGPoint as *mut c_void,
            )
        };
        let got_size = unsafe {
            AXValueGetValue(
                size.as_CFTypeRef() as AXValueRef,
                K_AX_VALUE_CG_SIZE,
                &mut extent as *mut CGSize as *mut c_void,
            )
        };

        if got_point && got_size {
            Ok(Some([point.x, point.y, extent.width, extent.height]))
        } else {
            Ok(None)
        }
    }

    /// The accessibility actions this element supports, in AT-SPI-ish spelling.
    fn actions(&self) -> Result<Vec<String>> {
        let mut names: CFArrayRef = std::ptr::null();
        let err = unsafe { AXUIElementCopyActionNames(self.0, &mut names) };
        if err != AX_ERROR_SUCCESS || names.is_null() {
            return Ok(Vec::new());
        }
        let array: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(names) };
        Ok(array.iter().map(|action| normalize_action_name(&action.to_string())).collect())
    }

    /// Perform a named accessibility action.
    pub fn perform_action(&self, action: &str) -> Result<()> {
        let native = denormalize_action_name(action);
        let cf_action = CFString::new(&native);
        let err = unsafe { AXUIElementPerformAction(self.0, cf_action.as_concrete_TypeRef()) };
        if err != AX_ERROR_SUCCESS {
            bail!("accessibility action `{action}` failed with AXError {err}");
        }
        Ok(())
    }

    /// Set a string attribute (used for `set_value` and focus).
    pub fn set_string_attribute(&self, name: &str, value: &str) -> Result<()> {
        let cf_name = CFString::new(name);
        let cf_value = CFString::new(value);
        let err = unsafe {
            AXUIElementSetAttributeValue(
                self.0,
                cf_name.as_concrete_TypeRef(),
                cf_value.as_CFTypeRef(),
            )
        };
        if err != AX_ERROR_SUCCESS {
            bail!("setting {name} failed with AXError {err}");
        }
        Ok(())
    }

    /// Give this element keyboard focus.
    pub fn set_focused(&self) -> Result<()> {
        let cf_name = CFString::new("AXFocused");
        let cf_value = CFBoolean::true_value();
        let err = unsafe {
            AXUIElementSetAttributeValue(
                self.0,
                cf_name.as_concrete_TypeRef(),
                cf_value.as_CFTypeRef(),
            )
        };
        if err != AX_ERROR_SUCCESS {
            bail!("focusing element failed with AXError {err}");
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Role and action name normalization
// ---------------------------------------------------------------------------

/// Map an `AXRole` onto the AT-SPI role vocabulary the CLI already speaks.
///
/// `ah desktop` grew up on Linux, so its documented roles ("push button",
/// "text", "frame") are AT-SPI spellings. Translating here means scripts and
/// assertions are portable across platforms instead of branching per OS.
pub fn normalize_role(ax_role: &str) -> String {
    match ax_role {
        "AXButton" => "push button",
        "AXRadioButton" => "radio button",
        "AXCheckBox" => "check box",
        "AXPopUpButton" => "combo box",
        "AXComboBox" => "combo box",
        "AXTextField" => "text",
        "AXTextArea" => "text",
        "AXStaticText" => "label",
        "AXWindow" => "frame",
        "AXSheet" => "dialog",
        "AXDrawer" => "panel",
        "AXGroup" => "panel",
        "AXScrollArea" => "scroll pane",
        "AXScrollBar" => "scroll bar",
        "AXList" => "list",
        "AXTable" => "table",
        "AXRow" => "table row",
        "AXColumn" => "table column",
        "AXCell" => "table cell",
        "AXOutline" => "tree",
        "AXTabGroup" => "page tab list",
        "AXToolbar" => "tool bar",
        "AXMenuBar" => "menu bar",
        "AXMenu" => "menu",
        "AXMenuItem" => "menu item",
        "AXImage" => "image",
        "AXLink" => "link",
        "AXSlider" => "slider",
        "AXProgressIndicator" => "progress bar",
        "AXSplitGroup" => "split pane",
        "AXApplication" => "application",
        "AXWebArea" => "document web",
        other => return other.strip_prefix("AX").unwrap_or(other).to_lowercase(),
    }
    .to_string()
}

/// Map an `AXAction` onto the AT-SPI action vocabulary.
fn normalize_action_name(ax_action: &str) -> String {
    match ax_action {
        "AXPress" => "click",
        "AXConfirm" => "activate",
        "AXShowMenu" => "show_menu",
        "AXIncrement" => "increment",
        "AXDecrement" => "decrement",
        "AXCancel" => "cancel",
        "AXRaise" => "raise",
        other => return other.strip_prefix("AX").unwrap_or(other).to_lowercase(),
    }
    .to_string()
}

/// Inverse of [`normalize_action_name`], accepting either spelling.
fn denormalize_action_name(action: &str) -> String {
    match action {
        "click" | "press" => "AXPress".to_string(),
        "activate" | "confirm" => "AXConfirm".to_string(),
        "show_menu" => "AXShowMenu".to_string(),
        "increment" => "AXIncrement".to_string(),
        "decrement" => "AXDecrement".to_string(),
        "cancel" => "AXCancel".to_string(),
        "raise" => "AXRaise".to_string(),
        already if already.starts_with("AX") => already.to_string(),
        other => format!("AX{}{}", other[..1].to_uppercase(), &other[1..]),
    }
}

/// Refine an `AXRole` with its `AXSubrole` where the subrole is what carries
/// the meaning the contract needs.
///
/// The password field is the case that forces this. AppKit's
/// `NSSecureTextField` reports role `AXTextField` — indistinguishable from a
/// plain field by role alone — and only its `AXSecureTextField` *subrole* says
/// it is a password entry. The golden contract requires role `password text`
/// there, so the subrole has to be consulted. Measured on the AppKit fixture:
/// role `AXTextField`, subrole `AXSecureTextField`.
///
/// Mac2 has no equivalent problem because it resolves the same control to
/// `XCUIElementTypeSecureTextField`; keeping both readers on `password text`
/// is what lets a script move between them.
pub fn normalize_role_with_subrole(ax_role: &str, ax_subrole: Option<&str>) -> String {
    match (ax_role, ax_subrole) {
        ("AXTextField", Some("AXSecureTextField")) => "password text".to_string(),
        _ => normalize_role(ax_role),
    }
}

/// Collect the boolean state attributes that are set on an element.
fn collect_states(element: &AxElement) -> Vec<String> {
    let mut states = Vec::new();
    // `enabled` and `disabled` are both emitted rather than treating the
    // absence of `enabled` as disabled: the shared read-node contract names
    // `disabled` as a required state, and the golden contracts assert it
    // positively on inert controls.
    match element.bool_attribute("AXEnabled").ok().flatten() {
        Some(true) => states.push("enabled".to_string()),
        Some(false) => states.push("disabled".to_string()),
        None => {}
    }
    if element.bool_attribute("AXFocused").ok().flatten().unwrap_or(false) {
        states.push("focused".to_string());
    }
    if element.attribute("AXFocused").ok().flatten().is_some() {
        states.push("focusable".to_string());
    }
    if element.bool_attribute("AXSelected").ok().flatten().unwrap_or(false) {
        states.push("selected".to_string());
    }
    if let Some(hidden) = element.bool_attribute("AXHidden").ok().flatten() {
        if !hidden {
            states.push("showing".to_string());
        }
    }
    states
}

// ---------------------------------------------------------------------------
// Tree construction
// ---------------------------------------------------------------------------

/// Build an [`AccessibilityNode`] tree rooted at `element`.
///
/// `path` uses the same `/role[index]` scheme as the Linux provider so element
/// paths mean the same thing on both platforms.
pub fn build_node(
    element: &AxElement,
    path: String,
    depth_remaining: u32,
) -> Result<AccessibilityNode> {
    let role = element
        .string_attribute("AXRole")?
        .map(|r| {
            let subrole = element.string_attribute("AXSubrole").ok().flatten();
            normalize_role_with_subrole(&r, subrole.as_deref())
        })
        .unwrap_or_else(|| UNKNOWN_ROLE.to_string());

    let name = element
        .string_attribute("AXTitle")?
        .or(element.string_attribute("AXDescription")?)
        .or(element.string_attribute("AXLabel")?)
        .unwrap_or_default();

    // AXValue is polymorphic: a string for text controls, a number for sliders
    // and progress indicators. Render both rather than dropping the numeric case.
    let value = match element.attribute("AXValue")? {
        Some(raw) => raw
            .downcast::<CFString>()
            .map(|s| s.to_string())
            .or_else(|| raw.downcast::<CFNumber>().and_then(|n| n.to_f64()).map(|n| n.to_string()))
            .or_else(|| raw.downcast::<CFBoolean>().map(|b| bool::from(b).to_string())),
        None => None,
    };

    let text = element.string_attribute("AXSelectedText")?.or_else(|| value.clone());

    let children = if depth_remaining == 0 {
        Vec::new()
    } else {
        // An application's windows live under AXWindows, which is disjoint from
        // AXChildren on several apps (Finder's AXChildren carries the menu bar
        // and the desktop, but no windows). Merge them so a single tree walk
        // sees the whole application, and dedupe because some apps report
        // windows in both places.
        let mut child_elements = element.children()?;
        if role == "application" {
            let existing: Vec<Option<[f64; 4]>> =
                child_elements.iter().map(|c| c.bounds().ok().flatten()).collect();
            for window in element.windows()? {
                let bounds = window.bounds().ok().flatten();
                let duplicate = bounds.is_some() && existing.contains(&bounds);
                if !duplicate {
                    child_elements.push(window);
                }
            }
        }

        let mut built = Vec::new();
        for (index, child) in child_elements.iter().enumerate() {
            let child_role = child
                .string_attribute("AXRole")
                .ok()
                .flatten()
                .map(|r| {
                    let subrole = child.string_attribute("AXSubrole").ok().flatten();
                    normalize_role_with_subrole(&r, subrole.as_deref())
                })
                .unwrap_or_else(|| "unknown".to_string());
            let child_path = format!("{path}/{}[{index}]", child_role.replace(' ', "_"));
            built.push(build_node(child, child_path, depth_remaining - 1)?);
        }
        built
    };

    Ok(AccessibilityNode {
        path,
        role,
        name,
        states: collect_states(element),
        value,
        text,
        bounds: element.bounds()?,
        actions: element.actions()?,
        children,
    })
}

/// A running application, as seen by the window server.
pub struct RunningApp {
    pub pid: i32,
    pub name: String,
    /// `CFBundleIdentifier`, when the process has one.
    ///
    /// Appium Mac2 addresses an application by bundle identifier, never by
    /// display name, so the identifier has to travel with the name from the
    /// one place that knows both. `lsappinfo list` already prints it on the
    /// record's `bundleID=` line, which is why this is captured during parsing
    /// instead of costing a second `lsappinfo info` call per lookup.
    pub bundle_id: Option<String>,
}

/// What `ah desktop list-apps --json` reports on macOS.
///
/// Deliberately *not* [`super::convenience::AppInfo`]: that is the Linux AT-SPI
/// shape (`role`, `states`, `childCount`), read out of an accessibility tree,
/// and macOS's Launch Services enumeration has none of those fields. There is
/// no shared cross-platform `list-apps` schema to reuse the way M1.c's
/// `ArtifactManifest` is shared across the capture verbs — so rather than
/// inventing one from the macOS side, this names the shape macOS already
/// printed, in one place, so the two legs of the M3.c isolated dispatch have a
/// single definition to agree on.
///
/// `deny_unknown_fields`, for the same reason [`WindowInfo`] carries it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacAppSummary {
    /// Display name, as Launch Services knows it.
    pub name: String,
    /// Process id.
    pub pid: i32,
}

impl From<&RunningApp> for MacAppSummary {
    fn from(app: &RunningApp) -> Self {
        Self {
            name: app.name.clone(),
            pid: app.pid,
        }
    }
}

/// List applications that currently have a GUI presence.
///
/// Shelling out to `lsappinfo` avoids linking AppKit (and pulling a full
/// application runtime) into the CLI just to enumerate processes.
pub fn list_running_apps() -> Result<Vec<RunningApp>> {
    let output = std::process::Command::new("lsappinfo")
        .arg("list")
        .output()
        .context("run lsappinfo to enumerate GUI applications")?;
    if !output.status.success() {
        bail!("lsappinfo exited with {}", output.status);
    }
    Ok(parse_lsappinfo(&String::from_utf8_lossy(&output.stdout)))
}

/// Parse `lsappinfo list` output into GUI applications.
///
/// Records are multi-line and begin with a numbered, quoted name; the pid lives
/// on a later `pid = N` line together with a `type="..."` classification:
///
/// ```text
///  3) "Microsoft AutoUpdate" ASN:0x0-0x424424:
///     bundleID="com.microsoft.autoupdate2"
///     pid = 11172 type="Foreground" flavor=3 …
/// ```
///
/// `BackgroundOnly` processes are skipped: they have no windows and no
/// accessibility tree, so listing them would be noise for automation callers.
fn parse_lsappinfo(text: &str) -> Vec<RunningApp> {
    let mut apps = Vec::new();
    let mut pending_name: Option<String> = None;
    let mut pending_bundle_id: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim();

        // A new record: `N) "Name" ASN:…`. Take the quoted name and hold it
        // until the record's pid line arrives.
        if let Some((ordinal, rest)) = trimmed.split_once(") ") {
            if ordinal.chars().all(|c| c.is_ascii_digit()) && !ordinal.is_empty() {
                if let Some(name) = quoted_prefix(rest.trim_start()) {
                    pending_name = Some(name);
                    pending_bundle_id = None;
                    continue;
                }
            }
        }

        // `bundleID="com.example.app"`, or `bundleID=[ NULL ]` for a process
        // that has no bundle at all.
        if let Some(rest) = trimmed.strip_prefix("bundleID=") {
            pending_bundle_id = quoted_prefix(rest.trim_start());
            continue;
        }

        let Some(pid_at) = trimmed.find("pid =") else {
            continue;
        };
        let Some(name) = pending_name.take() else {
            continue;
        };
        let bundle_id = pending_bundle_id.take();

        let digits: String = trimmed[pid_at + "pid =".len()..]
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let Ok(pid) = digits.parse::<i32>() else {
            continue;
        };

        // Only processes with a UI presence can answer accessibility queries.
        if trimmed.contains("type=\"BackgroundOnly\"") {
            continue;
        }

        apps.push(RunningApp {
            pid,
            name,
            bundle_id,
        });
    }

    apps
}

/// Extract a leading `"quoted"` token.
fn quoted_prefix(text: &str) -> Option<String> {
    let rest = text.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Resolve a running application by accessibility name.
///
/// An exact, case-insensitive name wins outright; a substring match is the
/// fallback so `--app chrome` keeps working. Every caller that addresses an
/// application by the name a human reads goes through here, so the two macOS
/// readers cannot disagree about which process `--app X` means.
pub fn resolve_running_app(app_name: &str) -> Result<RunningApp> {
    let apps = list_running_apps()?;
    let wanted = app_name.to_lowercase();
    let index = apps
        .iter()
        .position(|app| app.name.to_lowercase() == wanted)
        .or_else(|| apps.iter().position(|app| app.name.to_lowercase().contains(&wanted)))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no running application matches `{app_name}`; running: {}",
                apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
            )
        })?;
    Ok(apps.into_iter().nth(index).expect("index came from the same vector"))
}

/// Resolve an application by name to its accessibility element.
pub fn application_element(app_name: &str) -> Result<AxElement> {
    Ok(AxElement::application(resolve_running_app(app_name)?.pid))
}

/// Resolve an application by name to the bundle identifier Appium Mac2 needs.
///
/// Mac2's `appium:bundleId` capability is the only way to scope a session to an
/// application, and it takes an identifier, not a display name. A GUI process
/// without a bundle (a bare executable launched from a shell) cannot be
/// targeted at all, and saying so plainly beats letting Mac2 fail later with
/// "The app representing (null) could not be found".
pub fn bundle_id_for_app(app_name: &str) -> Result<String> {
    let app = resolve_running_app(app_name)?;
    app.bundle_id.ok_or_else(|| {
        anyhow::anyhow!(
            "running application `{}` (pid {}) has no CFBundleIdentifier, so Appium Mac2 \
             cannot scope a session to it. Launch it from a real .app bundle.",
            app.name,
            app.pid
        )
    })
}

/// The role [`build_node`] emits when an element answers no `AXRole` at all.
///
/// Named rather than spelled twice: [`application_tree_is_unreadable`] decides
/// on exactly this value, so the two cannot drift apart.
pub(super) const UNKNOWN_ROLE: &str = "unknown";

/// Whether a single-application tree describes an application whose
/// accessibility interface is not up, rather than an application with an empty
/// tree. Returns the reason, or `None` when the tree is readable.
///
/// # Why a successful-looking tree has to be rejected here
///
/// A process appears in `list_running_apps` as soon as it is launched, but its
/// `AXUIElement` answers nothing until the application has built its UI. In
/// that window `build_node` reads no `AXRole`, falls back to [`UNKNOWN_ROLE`],
/// finds no children, and [`desktop_tree`] used to return that as a **success**:
///
/// ```json
/// {"path":"/VoiceOver_Utility","role":"unknown","name":"","states":[],
///  "actions":[],"children":[]}
/// ```
///
/// Measured on a freshly booted managed guest: for the first ~3 seconds after
/// `open -a 'VoiceOver Utility'` every read returns exactly that 120-byte
/// document with exit status 0, and from ~5 seconds on the same read returns
/// the real 177 KB tree. A caller therefore could not tell "the application is
/// still launching" from "the application has nothing in it" — it received
/// well-formed JSON describing nothing and failed later, at whichever lookup
/// happened to come first, with no indication of why.
///
/// The desktop-wide branch of [`desktop_tree`] has always applied this test
/// (it skips presence-less processes rather than emitting empty nodes). This
/// makes the single-application branch apply the same one, and report it
/// instead of swallowing it, so a caller can retry a launch race and still see
/// a genuine "this application is not reachable".
pub(super) fn application_tree_is_unreadable(node: &AccessibilityNode) -> Option<&'static str> {
    if node.role == UNKNOWN_ROLE && node.children.is_empty() {
        return Some(
            "it answers no AXRole and vends no children, which is what a process that has been \
             launched but has not yet built its accessibility interface looks like",
        );
    }
    None
}

/// Build the desktop-wide tree, or the tree for one application.
pub fn desktop_tree(app: Option<&str>, max_depth: u32) -> Result<AccessibilityNode> {
    ensure_trusted()?;

    if let Some(app_name) = app {
        let resolved = resolve_running_app(app_name)?;
        let element = AxElement::application(resolved.pid);
        let node = build_node(
            &element,
            format!("/{}", app_name.replace(' ', "_")),
            max_depth,
        )?;
        if let Some(reason) = application_tree_is_unreadable(&node) {
            bail!(
                "running application `{}` (pid {}) has no readable accessibility tree: {reason}. \
                 If it was just launched, it is probably still starting up.",
                resolved.name,
                resolved.pid,
            );
        }
        return Ok(node);
    }

    // No single AX root spans applications, so synthesize one whose children
    // are the running applications. This mirrors what the Linux provider
    // returns for a whole-desktop query.
    let mut children = Vec::new();
    for app in list_running_apps()? {
        let element = AxElement::application(app.pid);
        // Applications without an accessibility presence (daemons, agents)
        // return no role; skip them rather than emitting empty nodes.
        if element.string_attribute("AXRole").ok().flatten().is_none() {
            continue;
        }
        let path = format!("/{}", app.name.replace(' ', "_"));
        if let Ok(node) = build_node(&element, path, max_depth.saturating_sub(1)) {
            children.push(node);
        }
    }

    Ok(AccessibilityNode {
        path: "/".to_string(),
        role: "desktop frame".to_string(),
        name: "Desktop".to_string(),
        states: vec!["enabled".to_string(), "showing".to_string()],
        value: None,
        text: None,
        bounds: None,
        actions: Vec::new(),
        children,
    })
}

/// A window belonging to an application, as needed for window verification.
///
/// `Deserialize` and `deny_unknown_fields` are here for the M3.c dispatch
/// boundary: when `ah desktop windows` is dispatched into the isolated session,
/// the outer leg re-parses the inner leg's `--json` through *this* type rather
/// than treating it as opaque JSON, so an inner leg that printed anything else
/// — prose, an error, another verb's payload, a macOS-only extra field — fails
/// at the boundary instead of being handed to the caller. Unlike M1.c's
/// [`ah_domain_types::desktop_artifacts::ArtifactManifest`], which is shared
/// cross-platform and therefore cannot carry `deny_unknown_fields` from the
/// macOS side alone, this type is macOS-local, so the boundary can be strict in
/// both directions.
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
}

/// List the windows of one application, or of every application.
///
/// This is the primitive the GUI launchers verify against: it answers "which
/// window is focused, and which workspace does it belong to" without walking a
/// whole accessibility tree.
pub fn list_windows(app: Option<&str>) -> Result<Vec<WindowInfo>> {
    ensure_trusted()?;

    let targets: Vec<RunningApp> = match app {
        Some(name) => {
            let apps = list_running_apps()?;
            let wanted = name.to_lowercase();
            apps.into_iter()
                .filter(|a| {
                    a.name.to_lowercase() == wanted || a.name.to_lowercase().contains(&wanted)
                })
                .collect()
        }
        None => list_running_apps()?,
    };

    let mut windows = Vec::new();
    for target in targets {
        let element = AxElement::application(target.pid);
        // A busy or window-less application yields nothing; that is not an
        // error for a desktop-wide listing.
        let Ok(app_windows) = element.windows() else {
            continue;
        };
        for window in app_windows {
            windows.push(WindowInfo {
                app: target.name.clone(),
                title: window.title().ok().flatten().unwrap_or_default(),
                document: window.document().ok().flatten(),
                focused: window.bool_attribute("AXFocused").ok().flatten().unwrap_or(false),
                bounds: window.bounds().ok().flatten(),
            });
        }
    }
    Ok(windows)
}

/// Depth-first walk yielding every node in `root`, including `root`.
pub fn flatten(root: &AccessibilityNode) -> Vec<&AccessibilityNode> {
    let mut out = vec![root];
    let mut index = 0;
    while index < out.len() {
        let node: &AccessibilityNode = out[index];
        for child in &node.children {
            out.push(child);
        }
        index += 1;
    }
    out
}

/// Find the node at an exact element path.
pub fn find_by_path<'a>(root: &'a AccessibilityNode, path: &str) -> Option<&'a AccessibilityNode> {
    flatten(root).into_iter().find(|node| node.path == path)
}

/// Resolve an element path back to a live [`AxElement`].
///
/// The tree snapshot carries paths, not element references, so acting on a
/// previously-found node means re-walking the live tree by index. Paths encode
/// child indices precisely so this is deterministic.
pub fn element_at_path(path: &str) -> Result<AxElement> {
    ensure_trusted()?;

    let mut segments = path.trim_start_matches('/').split('/');
    let app_segment = segments
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("element path `{path}` does not name an application"))?;

    let mut current = application_element(&app_segment.replace('_', " "))?;
    for segment in segments {
        let index: usize = segment
            .rsplit_once('[')
            .and_then(|(_, rest)| rest.strip_suffix(']'))
            .and_then(|digits| digits.parse().ok())
            .ok_or_else(|| {
                anyhow::anyhow!("malformed element path segment `{segment}` in `{path}`")
            })?;

        let children = current.children()?;
        if index >= children.len() {
            bail!(
                "element path `{path}` is stale: segment `{segment}` is out of range \
                 ({} children present)",
                children.len()
            );
        }
        current = children.into_iter().nth(index).expect("index checked above");
    }
    Ok(current)
}

/// Wait until `predicate` holds for the tree, polling until `timeout`.
pub fn wait_for(
    app: Option<&str>,
    max_depth: u32,
    timeout: Duration,
    predicate: impl Fn(&AccessibilityNode) -> bool,
) -> Result<AccessibilityNode> {
    let deadline = Instant::now() + timeout;
    let poll = Duration::from_millis(250);
    loop {
        if let Ok(tree) = desktop_tree(app, max_depth) {
            if predicate(&tree) {
                return Ok(tree);
            }
        }
        if Instant::now() >= deadline {
            bail!("timed out after {timeout:?} waiting for the accessibility condition");
        }
        std::thread::sleep(poll);
    }
}

// ---------------------------------------------------------------------------
// Input synthesis
// ---------------------------------------------------------------------------

/// RAII wrapper for a CoreFoundation-owned CGEvent.
struct CgEvent(*mut c_void);

impl Drop for CgEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0 as CFTypeRef) };
        }
    }
}

struct CgEventSource(*mut c_void);

impl Drop for CgEventSource {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0 as CFTypeRef) };
        }
    }
}

fn event_source() -> CgEventSource {
    CgEventSource(unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_HID_SYSTEM_STATE) })
}

/// Type Unicode text at the current focus.
///
/// Uses `CGEventKeyboardSetUnicodeString` rather than per-key virtual keycodes
/// so the text is delivered independently of the active keyboard layout —
/// typing "é" or "日本語" works without remapping.
pub fn type_text(text: &str) -> Result<()> {
    ensure_trusted()?;
    let source = event_source();

    // CGEventKeyboardSetUnicodeString takes UTF-16; chunk it because very long
    // strings are truncated by the window server.
    let utf16: Vec<u16> = text.encode_utf16().collect();
    for chunk in utf16.chunks(20) {
        let event = CgEvent(unsafe { CGEventCreateKeyboardEvent(source.0, 0, true) });
        if event.0.is_null() {
            bail!("failed to create a keyboard event for typing");
        }
        unsafe {
            CGEventKeyboardSetUnicodeString(event.0, chunk.len(), chunk.as_ptr());
            CGEventPost(K_CG_HID_EVENT_TAP, event.0);
        }
        // The window server drops events posted faster than it drains them.
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

/// Translate a key name to a macOS virtual keycode.
///
/// Covers the keys the automation vocabulary uses; unknown names are rejected
/// so a typo fails loudly instead of pressing the wrong key.
fn virtual_keycode(key: &str) -> Option<u16> {
    let code = match key.to_lowercase().as_str() {
        "return" | "enter" => 36,
        "tab" => 48,
        "space" => 49,
        "delete" | "backspace" => 51,
        "escape" | "esc" => 53,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "home" => 115,
        "end" => 119,
        "pageup" => 116,
        "pagedown" => 121,
        "f1" => 122,
        "f2" => 120,
        "f3" => 99,
        "f4" => 118,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f8" => 100,
        "f9" => 101,
        "f10" => 109,
        "f11" => 103,
        "f12" => 111,
        "a" => 0,
        "b" => 11,
        "c" => 8,
        "d" => 2,
        "e" => 14,
        "f" => 3,
        "g" => 5,
        "h" => 4,
        "i" => 34,
        "j" => 38,
        "k" => 40,
        "l" => 37,
        "m" => 46,
        "n" => 45,
        "o" => 31,
        "p" => 35,
        "q" => 12,
        "r" => 15,
        "s" => 1,
        "t" => 17,
        "u" => 32,
        "v" => 9,
        "w" => 13,
        "x" => 7,
        "y" => 16,
        "z" => 6,
        "0" => 29,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "5" => 23,
        "6" => 22,
        "7" => 26,
        "8" => 28,
        "9" => 25,
        _ => return None,
    };
    Some(code)
}

/// Parse a combination such as `ctrl+s`, `cmd+shift+p`, or `Return`.
///
/// Returns the modifier mask and the base keycode.
pub(super) fn parse_key_combination(combo: &str) -> Result<(u64, u16)> {
    let mut flags = 0u64;
    let mut base = None;

    for part in combo.split('+') {
        let part = part.trim();
        match part.to_lowercase().as_str() {
            "ctrl" | "control" => flags |= K_CG_EVENT_FLAG_MASK_CONTROL,
            "shift" => flags |= K_CG_EVENT_FLAG_MASK_SHIFT,
            "alt" | "option" | "opt" => flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE,
            "cmd" | "command" | "super" | "meta" => flags |= K_CG_EVENT_FLAG_MASK_COMMAND,
            _ => {
                base = Some(virtual_keycode(part).ok_or_else(|| {
                    anyhow::anyhow!("unknown key `{part}` in combination `{combo}`")
                })?);
            }
        }
    }

    let base =
        base.ok_or_else(|| anyhow::anyhow!("key combination `{combo}` names no non-modifier key"))?;
    Ok((flags, base))
}

/// One keyboard event [`press_key`] posts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyEventSpec {
    /// The virtual keycode of the non-modifier key.
    keycode: u16,
    /// `true` for the press, `false` for the release.
    down: bool,
    /// The modifier mask to write with `CGEventSetFlags`, or `None` to post
    /// the event carrying whatever flags it was born with.
    set_flags: Option<u64>,
}

/// The keyboard events [`press_key`] posts for `combo`, in order.
///
/// `set_flags` is *always* `Some`, zero included, and that is the whole point
/// of this function existing separately from [`press_key`]: a keyboard event
/// created from an event source inherits that source's idea of which modifiers
/// are held, so declining to call `CGEventSetFlags` for an unmodified key does
/// not mean "no modifiers" -- it means "whatever was held last".
///
/// Measured on macOS 26.5 while driving VoiceOver, where the consequence is
/// unmistakable because VoiceOver's own modifier is Control-Option: after one
/// `ah desktop key ctrl+alt+right`, a subsequent plain `ah desktop key tab` was
/// received as *VoiceOver+Tab* and announced "Ignoring next keypress" instead
/// of moving focus. Every later key inherited the same ghost modifiers, so the
/// fixture could not be navigated at all.
///
/// [`press_key`] itself posts real events into the window server and so cannot
/// run under `cargo test`; this plan is the part a unit test can hold.
fn key_event_plan(combo: &str) -> Result<[KeyEventSpec; 2]> {
    let (flags, keycode) = parse_key_combination(combo)?;
    Ok([
        KeyEventSpec {
            keycode,
            down: true,
            set_flags: Some(flags),
        },
        KeyEventSpec {
            keycode,
            down: false,
            set_flags: Some(flags),
        },
    ])
}

/// Press (and release) a key combination.
pub fn press_key(combo: &str) -> Result<()> {
    ensure_trusted()?;
    let source = event_source();

    for spec in key_event_plan(combo)? {
        let event =
            CgEvent(unsafe { CGEventCreateKeyboardEvent(source.0, spec.keycode, spec.down) });
        if event.0.is_null() {
            bail!("failed to create a keyboard event for `{combo}`");
        }
        unsafe {
            if let Some(flags) = spec.set_flags {
                CGEventSetFlags(event.0, flags);
            }
            CGEventPost(K_CG_HID_EVENT_TAP, event.0);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// Click at absolute screen coordinates.
pub fn click_at(x: f64, y: f64, button: &str) -> Result<()> {
    ensure_trusted()?;
    let (down_type, up_type, button_id) = match button {
        "right" => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP, 1),
        "left" | "" => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP, 0),
        other => bail!("unsupported mouse button `{other}` (expected `left` or `right`)"),
    };

    let source = event_source();
    let position = CGPoint { x, y };

    // Move first: applications that track hover state need the move event to
    // resolve which element the subsequent click targets.
    let move_event =
        CgEvent(unsafe { CGEventCreateMouseEvent(source.0, K_CG_EVENT_MOUSE_MOVED, position, 0) });
    unsafe { CGEventPost(K_CG_HID_EVENT_TAP, move_event.0) };
    std::thread::sleep(Duration::from_millis(20));

    for event_type in [down_type, up_type] {
        let event =
            CgEvent(unsafe { CGEventCreateMouseEvent(source.0, event_type, position, button_id) });
        if event.0.is_null() {
            bail!("failed to create a mouse event at ({x}, {y})");
        }
        unsafe { CGEventPost(K_CG_HID_EVENT_TAP, event.0) };
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Scroll at absolute screen coordinates by a number of lines.
pub fn scroll_at(x: f64, y: f64, delta_y: i32) -> Result<()> {
    ensure_trusted()?;
    let source = event_source();

    let move_event = CgEvent(unsafe {
        CGEventCreateMouseEvent(source.0, K_CG_EVENT_MOUSE_MOVED, CGPoint { x, y }, 0)
    });
    unsafe { CGEventPost(K_CG_HID_EVENT_TAP, move_event.0) };
    std::thread::sleep(Duration::from_millis(20));

    let event = CgEvent(unsafe {
        CGEventCreateScrollWheelEvent(source.0, K_CG_SCROLL_EVENT_UNIT_LINE, 1, delta_y)
    });
    if event.0.is_null() {
        bail!("failed to create a scroll event at ({x}, {y})");
    }
    unsafe { CGEventPost(K_CG_HID_EVENT_TAP, event.0) };
    Ok(())
}

/// Drag from one screen coordinate to another.
pub fn drag(from: (f64, f64), to: (f64, f64)) -> Result<()> {
    ensure_trusted()?;
    let source = event_source();
    let start = CGPoint {
        x: from.0,
        y: from.1,
    };
    let end = CGPoint { x: to.0, y: to.1 };

    let down =
        CgEvent(unsafe { CGEventCreateMouseEvent(source.0, K_CG_EVENT_LEFT_MOUSE_DOWN, start, 0) });
    unsafe { CGEventPost(K_CG_HID_EVENT_TAP, down.0) };
    std::thread::sleep(Duration::from_millis(30));

    // Interpolate: a single jump is frequently treated as a click by
    // applications that require movement to begin a drag.
    const STEPS: i32 = 10;
    for step in 1..=STEPS {
        let ratio = f64::from(step) / f64::from(STEPS);
        let point = CGPoint {
            x: start.x + (end.x - start.x) * ratio,
            y: start.y + (end.y - start.y) * ratio,
        };
        let moved = CgEvent(unsafe {
            CGEventCreateMouseEvent(source.0, K_CG_EVENT_LEFT_MOUSE_DRAGGED, point, 0)
        });
        unsafe { CGEventPost(K_CG_HID_EVENT_TAP, moved.0) };
        std::thread::sleep(Duration::from_millis(15));
    }

    let up =
        CgEvent(unsafe { CGEventCreateMouseEvent(source.0, K_CG_EVENT_LEFT_MOUSE_UP, end, 0) });
    unsafe { CGEventPost(K_CG_HID_EVENT_TAP, up.0) };
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Role translation must produce the AT-SPI vocabulary the CLI documents,
    /// so assertions written against Linux keep working on macOS.
    #[test]
    #[serial_test::parallel(env)]
    fn normalizes_ax_roles_to_atspi_vocabulary() {
        assert_eq!(normalize_role("AXButton"), "push button");
        assert_eq!(normalize_role("AXTextArea"), "text");
        assert_eq!(normalize_role("AXWindow"), "frame");
        assert_eq!(normalize_role("AXStaticText"), "label");
        // Unknown roles degrade to a lowercased, de-prefixed spelling rather
        // than leaking the raw AX name.
        assert_eq!(normalize_role("AXSomethingNew"), "somethingnew");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalizes_and_denormalizes_actions() {
        assert_eq!(normalize_action_name("AXPress"), "click");
        assert_eq!(denormalize_action_name("click"), "AXPress");
        // Round-trips through either spelling.
        assert_eq!(denormalize_action_name("AXPress"), "AXPress");
        assert_eq!(denormalize_action_name("activate"), "AXConfirm");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_key_combinations_with_modifiers() {
        let (flags, code) = parse_key_combination("cmd+shift+p").unwrap();
        assert_eq!(
            flags,
            K_CG_EVENT_FLAG_MASK_COMMAND | K_CG_EVENT_FLAG_MASK_SHIFT
        );
        assert_eq!(code, 35); // 'p'

        let (flags, code) = parse_key_combination("Return").unwrap();
        assert_eq!(flags, 0);
        assert_eq!(code, 36);

        // ctrl and control are both accepted, as are alt/option and cmd/super.
        assert_eq!(
            parse_key_combination("control+s").unwrap(),
            parse_key_combination("ctrl+s").unwrap()
        );
        assert_eq!(
            parse_key_combination("super+a").unwrap(),
            parse_key_combination("cmd+a").unwrap()
        );
    }

    /// An unmodified key must *clear* the modifiers, not inherit them.
    ///
    /// The event source remembers which modifiers were last held, so a plan
    /// that leaves the flags alone for a plain key (`set_flags: None`) posts
    /// that key with whatever the previous combination set. Under VoiceOver,
    /// whose modifier is Control-Option, that turned a plain Tab issued after
    /// `ctrl+alt+right` into VoiceOver+Tab — "Ignoring next keypress" — and
    /// every key after it inherited the same ghost modifiers.
    #[test]
    #[serial_test::parallel(env)]
    fn plain_keys_are_planned_with_an_explicit_empty_modifier_mask() {
        // The exact sequence that ghosted: a VoiceOver command, then Tab.
        let vo_command = key_event_plan("ctrl+alt+right").unwrap();
        for spec in vo_command {
            assert_eq!(
                spec.set_flags,
                Some(K_CG_EVENT_FLAG_MASK_CONTROL | K_CG_EVENT_FLAG_MASK_ALTERNATE)
            );
        }

        for combo in ["tab", "escape", "Return", "a"] {
            let plan = key_event_plan(combo).unwrap();
            for spec in plan {
                assert_eq!(
                    spec.set_flags,
                    Some(0),
                    "`{combo}` must be posted with an explicitly empty modifier \
                     mask; `None` would let it inherit the event source's last \
                     modifiers (VoiceOver's Control-Option, in the case this \
                     guards)"
                );
            }
        }
    }

    /// The plan is a press followed by a release of the same key, and both
    /// halves carry the same modifiers — a release that dropped them would
    /// leave the source holding them for the next key.
    #[test]
    #[serial_test::parallel(env)]
    fn key_plan_is_a_press_then_a_release_of_one_key() {
        let [down, up] = key_event_plan("cmd+shift+p").unwrap();
        assert!(down.down);
        assert!(!up.down);
        assert_eq!(down.keycode, 35); // 'p'
        assert_eq!(up.keycode, down.keycode);
        assert_eq!(up.set_flags, down.set_flags);

        assert!(key_event_plan("ctrl+notakey").is_err());
    }

    /// A single-application read must not report "the application is still
    /// launching" as a successful, empty tree.
    ///
    /// `desktop_tree` posts no events but does talk to the accessibility
    /// server, so it cannot run under `cargo test`; the decision it makes is
    /// therefore `application_tree_is_unreadable`, exactly as `press_key`'s
    /// decision is `key_event_plan`. The first case below is the *verbatim*
    /// document measured on a freshly booted guest during the ~3 seconds after
    /// `open -a 'VoiceOver Utility'`, deserialized rather than hand-built so
    /// the test is pinned to the real wire shape.
    ///
    /// Verified non-vacuous by restoring the predicate to `None` (i.e. removing
    /// the check): the first assertion fails with
    /// `the launching-application tree must be rejected`. Loosening it to test
    /// only `children.is_empty()` instead fails the third case, and loosening
    /// it to only `role == UNKNOWN_ROLE` fails the fourth.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launching_application_is_not_a_readable_tree() {
        let launching: AccessibilityNode = serde_json::from_str(
            r#"{"path":"/VoiceOver_Utility","role":"unknown","name":"","states":[],
                "actions":[],"children":[]}"#,
        )
        .expect("the measured document deserializes");
        assert!(
            application_tree_is_unreadable(&launching).is_some(),
            "the launching-application tree must be rejected"
        );

        // The same application three seconds later: a real role, real children.
        let settled: AccessibilityNode = serde_json::from_str(
            r#"{"path":"/VoiceOver_Utility","role":"application","name":"VoiceOver Utility",
                "states":[],"actions":[],"children":[
                  {"path":"/VoiceOver_Utility/window[0]","role":"window","name":"VoiceOver Utility",
                   "states":[],"actions":[],"children":[]}]}"#,
        )
        .expect("the settled document deserializes");
        assert!(application_tree_is_unreadable(&settled).is_none());

        // An application that answers a real role but has no windows open yet
        // is readable — rejecting it would break every `--app` read of an
        // agent or a menu-bar-only application.
        let roled_but_childless: AccessibilityNode = serde_json::from_str(
            r#"{"path":"/Dock","role":"application","name":"Dock","states":[],
                "actions":[],"children":[]}"#,
        )
        .expect("deserializes");
        assert!(application_tree_is_unreadable(&roled_but_childless).is_none());

        // And an element that answers no role but *does* vend children has an
        // accessibility presence, whatever its role reads as.
        let childful_unknown: AccessibilityNode = serde_json::from_str(
            r#"{"path":"/X","role":"unknown","name":"","states":[],"actions":[],
                "children":[{"path":"/X/group[0]","role":"group","name":"","states":[],
                             "actions":[],"children":[]}]}"#,
        )
        .expect("deserializes");
        assert!(application_tree_is_unreadable(&childful_unknown).is_none());
    }

    /// One uncooperative element must not cost the caller the whole tree.
    ///
    /// `kAXErrorFailure` (-25200) is what the accessibility server returns for
    /// `AXTitle` on elements inside *VoiceOver Utility*'s menu bar: a
    /// full-depth `ah desktop tree --app "VoiceOver Utility"` aborted on it
    /// while `--max-depth 3` of the same app succeeded.
    #[test]
    #[serial_test::parallel(env)]
    fn ax_error_failure_reads_as_an_absent_attribute() {
        assert_eq!(
            classify_attribute_error(AX_ERROR_FAILURE),
            AttributeOutcome::Absent,
            "kAXErrorFailure must be absorbed like the other \
             this-element-has-no-such-attribute errors; propagating it aborts \
             the whole walk over a single element"
        );

        // The rest of the absent family, so widening it cannot quietly drop
        // one of the cases that already worked.
        for err in [
            AX_ERROR_SUCCESS, // success with a null value
            AX_ERROR_NO_VALUE,
            AX_ERROR_ATTRIBUTE_UNSUPPORTED,
            AX_ERROR_NOT_IMPLEMENTED,
            AX_ERROR_CANNOT_COMPLETE,
            AX_ERROR_INVALID_ELEMENT,
        ] {
            assert_eq!(classify_attribute_error(err), AttributeOutcome::Absent);
        }
    }

    /// Tolerating -25200 must not turn the classifier into a blanket
    /// swallow-everything: a revoked Accessibility grant and an error nobody
    /// has classified still have to be loud.
    #[test]
    #[serial_test::parallel(env)]
    fn permission_and_unclassified_ax_errors_stay_fatal() {
        assert_eq!(
            classify_attribute_error(AX_ERROR_API_DISABLED),
            AttributeOutcome::ApiDisabled
        );
        // kAXErrorIllegalArgument and kAXErrorActionUnsupported: real errors
        // this code has no story for, so they must surface.
        assert_eq!(classify_attribute_error(-25201), AttributeOutcome::Fatal);
        assert_eq!(classify_attribute_error(-25206), AttributeOutcome::Fatal);
    }

    /// A typo must fail loudly: silently pressing the wrong key would make a
    /// submit-automation step corrupt whatever holds focus.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_unknown_keys_and_modifier_only_combinations() {
        assert!(parse_key_combination("ctrl+notakey").is_err());
        assert!(parse_key_combination("shift").is_err());
    }

    /// Records are multi-line: the name is on the numbered header line and the
    /// pid arrives several lines later. An earlier revision looked for `pid=`
    /// on the header line and consequently found zero applications.
    #[test]
    #[serial_test::parallel(env)]
    fn parses_multiline_lsappinfo_records() {
        let sample = r#" 1) "loginwindow" ASN:0x0-0x3a23a2: 
    bundleID="com.apple.loginwindow"
    bundle path="/System/Library/CoreServices/loginwindow.app"
    pid = 1082 type="UIElement" flavor=3 Version="3085.5.3" Arch=ARM64 
    coalition: 21508
 2) "universalaccessd" ASN:0x0-0x422422: 
    bundleID=[ NULL ] 
    pid = 11147 !signalled type="BackgroundOnly" flavor=3 Arch=ARM64 
 3) "Microsoft AutoUpdate" ASN:0x0-0x424424: 
    bundleID="com.microsoft.autoupdate2"
    pid = 11172 type="Foreground" flavor=3 Version="4.84" Arch=ARM64 
"#;

        let apps = parse_lsappinfo(sample);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();

        // UIElement and Foreground apps have a UI presence and are kept.
        assert_eq!(names, vec!["loginwindow", "Microsoft AutoUpdate"]);
        assert_eq!(apps[0].pid, 1082);
        // Names containing spaces survive intact.
        assert_eq!(apps[1].pid, 11172);
        // BackgroundOnly processes answer no accessibility query, so they are
        // omitted rather than listed as automatable.
        assert!(!names.contains(&"universalaccessd"));

        // The bundle identifier rides along with the name, because Appium Mac2
        // can only target an application by identifier.
        assert_eq!(apps[0].bundle_id.as_deref(), Some("com.apple.loginwindow"));
        assert_eq!(
            apps[1].bundle_id.as_deref(),
            Some("com.microsoft.autoupdate2")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bundle_id_is_none_for_a_process_without_a_bundle() {
        // `bundleID=[ NULL ]` must not be mistaken for an identifier, and must
        // not leak from the preceding record either.
        let sample = r#" 1) "Bundled" ASN:0x0-0x1:
    bundleID="com.example.bundled"
    pid = 101 type="Foreground"
 2) "Bare" ASN:0x0-0x2:
    bundleID=[ NULL ]
    pid = 202 type="Foreground"
"#;
        let apps = parse_lsappinfo(sample);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].bundle_id.as_deref(), Some("com.example.bundled"));
        assert_eq!(apps[1].name, "Bare");
        assert_eq!(apps[1].bundle_id, None);
    }

    /// The subrole is what distinguishes a password field on macOS: AppKit
    /// reports `NSSecureTextField` with role `AXTextField`, exactly like a
    /// plain field, and only the `AXSecureTextField` subrole differs.
    #[test]
    #[serial_test::parallel(env)]
    fn secure_text_field_subrole_becomes_the_password_role() {
        assert_eq!(
            normalize_role_with_subrole("AXTextField", Some("AXSecureTextField")),
            "password text"
        );
        assert_eq!(
            normalize_role_with_subrole("AXTextField", None),
            "text",
            "a plain text field must not be reported as a password field"
        );
        assert_eq!(
            normalize_role_with_subrole("AXTextField", Some("AXSearchField")),
            "text"
        );
        // Every other role is unaffected by whatever subrole it carries.
        assert_eq!(
            normalize_role_with_subrole("AXButton", Some("AXCloseButton")),
            "push button"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn flattens_tree_depth_first() {
        let leaf = |path: &str| AccessibilityNode {
            path: path.to_string(),
            role: "push button".to_string(),
            name: String::new(),
            states: vec![],
            value: None,
            text: None,
            bounds: None,
            actions: vec![],
            children: vec![],
        };
        let root = AccessibilityNode {
            children: vec![leaf("/a"), leaf("/b")],
            ..leaf("/")
        };

        let all = flatten(&root);
        assert_eq!(all.len(), 3);
        assert!(find_by_path(&root, "/b").is_some());
        assert!(find_by_path(&root, "/missing").is_none());
    }
}
