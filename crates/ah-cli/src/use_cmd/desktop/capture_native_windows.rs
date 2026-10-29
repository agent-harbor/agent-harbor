// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native Windows reader of `ah desktop snapshot` (SDS15): Microsoft UI
//! Automation over COM, for the foreground window.
//!
//! **Not yet compiled or run** (milestone SDS15, Outstanding Tasks): it was
//! written on a Linux host with no Windows toolchain, so it sits behind the
//! `native-desktop-snapshot` feature, off by default, until a Windows run
//! verifies it.
//!
//! What it reads: the foreground window (`GetForegroundWindow`), its title,
//! process image name (the application identity), display affinity
//! (`GetWindowDisplayAffinity`: anything but `WDA_NONE` means the window
//! asked to be excluded from capture) and its UI Automation control-view
//! tree: name, control type, bounding rectangle, `IsPassword` (a password
//! edit becomes a `text-field` with the `protected` state, GuiAssert's C3,
//! and its value is never read) and the Value pattern's value. It takes no
//! pixels yet.
//!
//! UI Automation: <https://learn.microsoft.com/windows/win32/winauto/entry-uiauto-win32>;
//! IsPassword: <https://learn.microsoft.com/windows/win32/winauto/uiauto-automation-element-propids>;
//! GetWindowDisplayAffinity:
//! <https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-getwindowdisplayaffinity>.

use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use ah_screen_activity::snapshot::{
    CapturedFrame, OcrText, RedactedFrame, SnapshotSource, SourceError,
};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, UIA_ButtonControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_TextControlTypeId, UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowDisplayAffinity, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, WDA_NONE,
};
use windows::core::PWSTR;

fn failed(e: impl std::fmt::Display) -> SourceError {
    SourceError::Failed(e.to_string())
}

/// The UI Automation reader.
pub struct UiaSnapshotSource {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    foreground: HWND,
}

impl UiaSnapshotSource {
    /// A reader on a COM multithreaded apartment.
    pub fn new() -> anyhow::Result<Self> {
        // SAFETY: plain COM initialisation and instantiation; `S_FALSE`
        // (already initialised) is success. (`windows` 0.52 already answers a
        // `Result` here.)
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)?;
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let walker = automation.ControlViewWalker()?;
            Ok(Self {
                automation,
                walker,
                foreground: HWND::default(),
            })
        }
    }

    fn element_node(&self, element: &IUIAutomationElement, path: String, budget: &mut u32) -> Node {
        *budget = budget.saturating_sub(1);
        // SAFETY: COM property reads on a live element; a failed read is
        // an absent property.
        let (control, name, rect, password) = unsafe {
            (
                element.CurrentControlType().unwrap_or_default(),
                element.CurrentName().map(|b| b.to_string()).unwrap_or_default(),
                element.CurrentBoundingRectangle().ok(),
                element.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false),
            )
        };
        let role = match control {
            c if c == UIA_WindowControlTypeId => "window",
            c if c == UIA_EditControlTypeId => "text-field",
            c if c == UIA_DocumentControlTypeId => "text-area",
            c if c == UIA_TextControlTypeId => "label",
            c if c == UIA_ButtonControlTypeId => "button",
            c if c == UIA_ComboBoxControlTypeId => "combo-box",
            c if c == UIA_HyperlinkControlTypeId => "link",
            _ => "other",
        };
        // C3: a password field's value is never read.
        let value = if password {
            None
        } else {
            // SAFETY: as above.
            unsafe {
                element
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.CurrentValue())
                    .map(|b| b.to_string())
                    .ok()
                    .filter(|v| !v.is_empty())
            }
        };
        let mut states = Vec::new();
        if password {
            states.push("protected".to_string());
        }
        let mut children = Vec::new();
        let mut index = 0usize;
        // SAFETY: tree walking over live elements; an error ends the walk
        // at that level (no child, or the element went away).
        let mut child = unsafe { self.walker.GetFirstChildElement(element).ok() };
        while let Some(current) = child {
            if *budget == 0 {
                break;
            }
            children.push(self.element_node(&current, format!("{path}/node[{index}]"), budget));
            index += 1;
            child = unsafe { self.walker.GetNextSiblingElement(&current).ok() };
        }
        Node {
            path,
            role: role.to_string(),
            native_role: format!("uia:{}", control.0),
            name: (!name.is_empty()).then_some(name),
            value: value.clone(),
            text: value,
            description: None,
            bounds: rect.map(|r: RECT| {
                [
                    i64::from(r.left),
                    i64::from(r.top),
                    i64::from(r.right - r.left),
                    i64::from(r.bottom - r.top),
                ]
            }),
            states,
            actions: Vec::new(),
            child_count: children.len() as i64,
            children,
        }
    }
}

/// The image file name of `pid`'s process, without its directory.
fn process_name(pid: u32) -> Option<String> {
    // SAFETY: a query-only handle, closed below; the buffer outlives the
    // call and its length is passed in.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        ok.ok()?;
        let full = String::from_utf16_lossy(&buffer[..len as usize]);
        full.rsplit(['\\', '/']).next().map(str::to_string)
    }
}

impl SnapshotSource for UiaSnapshotSource {
    fn windows(&mut self) -> Result<Vec<Window>, SourceError> {
        // SAFETY: plain Win32 reads of the foreground window.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0 == 0 {
                return Ok(Vec::new());
            }
            self.foreground = hwnd;
            let mut title = [0u16; 512];
            let len = GetWindowTextW(hwnd, &mut title);
            let title = String::from_utf16_lossy(&title[..len.max(0) as usize]);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect).map_err(failed)?;
            Ok(vec![Window {
                id: format!("{}", hwnd.0),
                pid: i64::from(pid),
                app: process_name(pid).unwrap_or_default(),
                app_id: None,
                title: (!title.is_empty()).then_some(title),
                document: None,
                bounds: [
                    i64::from(rect.left),
                    i64::from(rect.top),
                    i64::from(rect.right - rect.left),
                    i64::from(rect.bottom - rect.top),
                ],
                display: None,
                layer: 0,
                on_screen: true,
                focused: true,
                minimized: false,
            }])
        }
    }

    fn window_tree(&mut self, window: &Window, max_nodes: u32) -> Result<TreeData, SourceError> {
        let hwnd = HWND(window.id.parse::<isize>().map_err(failed)?);
        // SAFETY: element from a window handle we just read.
        let element = unsafe { self.automation.ElementFromHandle(hwnd) }.map_err(failed)?;
        let mut budget = max_nodes;
        let root = self.element_node(
            &element,
            format!("/app[{}]/window[0]", window.pid),
            &mut budget,
        );
        let count = max_nodes - budget;
        Ok(TreeData {
            root,
            node_count: i64::from(count),
            truncated: budget == 0,
        })
    }

    fn capture_window(&mut self, _window: &Window) -> Result<CapturedFrame, SourceError> {
        Err(SourceError::Unsupported(
            "the native Windows reader takes no pixels yet".into(),
        ))
    }

    fn capture_display(&mut self) -> Result<CapturedFrame, SourceError> {
        Err(SourceError::Unsupported(
            "the native Windows reader takes no pixels yet".into(),
        ))
    }

    fn ocr(&mut self, _frame: &RedactedFrame) -> Result<OcrText, SourceError> {
        Err(SourceError::Unsupported(
            "the native Windows reader has no OCR".into(),
        ))
    }

    fn capture_protected(&mut self, window: &Window) -> Option<bool> {
        let hwnd = HWND(window.id.parse::<isize>().ok()?);
        let mut affinity = 0u32;
        // SAFETY: a read of the window's display affinity.
        unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.ok()?;
        Some(affinity != WDA_NONE.0)
    }
}
