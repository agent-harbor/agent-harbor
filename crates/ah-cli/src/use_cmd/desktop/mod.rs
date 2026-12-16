// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop` subcommand — desktop automation substrate and diagnostics.

pub mod actions;
pub mod appium_manager;
#[cfg(unix)]
pub mod appium_server;
pub mod browser_profile;
pub mod capture;
// SDS15: `ah desktop snapshot`, `detect-changes`, `detect-windows`.
pub mod capture_blocks;
// SDS15 native snapshot readers, verified on neither platform yet (the
// `native-desktop-snapshot` feature is off by default).
#[cfg(all(target_os = "macos", feature = "native-desktop-snapshot"))]
pub mod capture_native_macos;
#[cfg(all(target_os = "windows", feature = "native-desktop-snapshot"))]
pub mod capture_native_windows;
pub mod convenience;
pub mod daemon_input;
pub mod doctor;
pub mod elements;
pub mod focus_window;
// SEC-828: the login-session gate and its host-only secret store. Unix-wide
// rather than macOS-only so their refusals run on every Unix CI host.
#[cfg(unix)]
pub mod gate;
// Unix-wide rather than macOS-only so its symlink/ownership refusals run on
// every Unix CI host; only `macos_isolated` (its caller) is gated.
#[cfg(unix)]
pub mod isolated_dispatch_files;
pub mod lifecycle;
#[cfg(target_os = "linux")]
pub mod linux_pointer;
pub mod linux_substrate;
pub mod login_session_cmd;
pub mod login_surface_registry;
// Deliberately not gated to macOS: the normalization and kind-classification
// halves are pure and are asserted on every platform's CI, which is what keeps
// the three taps' one schema honest. Only the AX observer itself is gated.
pub mod macos_announcements;
#[cfg(target_os = "macos")]
pub mod macos_appium;
// Deliberately not gated to macOS, for the same reason as
// `macos_announcements`: the container and argv halves are pure, and running
// their anti-vacuity controls (a zero-byte screenshot, a recording with no
// `moov`) on every platform's CI is what keeps "the artifact is valid" from
// decaying into "the artifact exists". Only the capture itself is gated.
pub mod macos_capture;
#[cfg(target_os = "macos")]
pub mod macos_isolated;
pub mod macos_substrate;
pub mod mcp_exec;
pub mod mcp_server;
pub mod mcp_tools;
pub mod ocr;
pub mod pointer;
pub mod provider;
pub mod remote_view_registry;
pub mod rustdesk_host_claim;
pub mod rustdesk_provider;
pub mod script_runner;
#[cfg(unix)]
pub mod secret_store;
pub mod session;
pub mod session_remote_view;
pub mod session_supervisor;
pub mod speech;
pub mod substrate;
pub mod substrate_pacing;
pub mod substrate_runner;
pub mod substrate_session;
pub mod tree;
pub mod wayvnc_provider;
pub mod webdriver;
pub mod windows;

use clap::{Args, Subcommand};

#[derive(Args, Clone, Debug)]
pub struct DesktopArgs {
    /// Desktop substrate for this command: `guiassert` (GuiAssert's
    /// `guiassert` CLI / `guiassert serve`, see
    /// specs/Computer-Use/GuiAssert-Substrate.md; the default on Linux) or
    /// `native` (the default on macOS and Windows). Overrides
    /// `AH_DESKTOP_SUBSTRATE`.
    #[arg(long, global = true, value_enum)]
    pub substrate: Option<substrate::DesktopSubstrate>,

    #[command(subcommand)]
    pub subcommand: DesktopCommands,
}

#[derive(Subcommand, Clone, Debug)]
pub enum DesktopCommands {
    /// Manage long-lived desktop automation sessions
    Session(session::SessionArgs),
    /// Check desktop automation prerequisites and report capabilities
    Doctor(doctor::DoctorArgs),
    /// Query the accessibility tree via Appium WebDriver
    Tree(tree::TreeArgs),
    /// List top-level windows with their workspace identity (title, document,
    /// focus), for window-isolation verification by GUI-class launchers
    Windows(windows::WindowsArgs),
    /// Bring a window to the front by the id `windows --json` reports (M11)
    FocusWindow(focus_window::FocusWindowArgs),
    /// Find elements matching role, name, or state filters
    Find(elements::FindElementsArgs),
    /// Get details about a specific element by path
    Element(elements::GetElementArgs),
    /// Get text content of an element
    Text(elements::GetTextArgs),
    /// Wait for a condition to be met in the accessibility tree
    Wait(elements::WaitArgs),
    /// Invoke an accessibility action on an element (click, activate, set_value)
    Action(actions::DoActionArgs),
    /// Set keyboard focus to an element
    Focus(actions::FocusArgs),
    /// Type text at current focus
    Type(actions::TypeArgs),
    /// Press a key combination (e.g., "ctrl+s", "Return")
    Key(actions::KeyArgs),
    /// Click at screen coordinates
    Click(pointer::ClickArgs),
    /// Scroll at screen coordinates
    Scroll(pointer::ScrollArgs),
    /// Drag from one coordinate to another
    Drag(pointer::DragArgs),
    /// Execute a desktop automation script (JS/TS)
    RunScript(script_runner::RunScriptArgs),
    /// Launch an application and wait for it to appear in the accessibility tree
    Launch(convenience::LaunchArgs),
    /// List running applications with their accessibility status
    ListApps(convenience::ListAppsArgs),
    /// Take a screenshot of the desktop
    Screenshot(capture::ScreenshotArgs),
    /// Capture a running application's screens, with the navigation that
    /// reached each one, into a feedback content directory (mockup source
    /// material)
    CapturePass(capture::CapturePassArgs),
    /// Record the desktop for a fixed duration
    Record(capture::RecordArgs),
    /// Start an asynchronous desktop recording
    RecordStart(capture::RecordStartArgs),
    /// Stop an asynchronous desktop recording
    RecordStop(capture::RecordStopArgs),
    /// Open an interactive login browser on Linux for a login request,
    /// surfacing it either as a real top-level desktop window or through the
    /// request-scoped WebUI remote viewer, depending on whether a usable local
    /// desktop is available.
    LoginSession(login_session_cmd::LoginSessionArgs),
    /// Run OCR on a screenshot of the desktop or a region
    Ocr(ocr::OcrArgs),
    /// Accessibility snapshot of the focused window (text, roles, bounds,
    /// application, title, browser URL), with secure fields, private
    /// windows, protected surfaces and the configured deny lists excluded
    Snapshot(capture_blocks::SnapshotArgs),
    /// Mark which of a sequence of PNG frames are new visual states (SSIM)
    DetectChanges(capture_blocks::DetectChangesArgs),
    /// Find windows in an image, or in the redacted display, from pixels alone
    DetectWindows(capture_blocks::DetectWindowsArgs),
    /// Start speech capture (launch Orca with custom speech-dispatcher output module)
    SrStart(speech::SrStartArgs),
    /// Stop speech capture
    SrStop(speech::SrStopArgs),
    /// Get all captured speech events
    SrGetSpeech(speech::SrGetSpeechArgs),
    /// Get the most recent utterance
    SrLastUtterance(speech::SrLastUtteranceArgs),
    /// Send a navigation command to Orca (next, previous, read_all)
    SrNavigate(speech::SrNavigateArgs),
    /// Speak a specific element via AT-SPI
    SrSpeakElement(speech::SrSpeakElementArgs),
    /// Assert expected text was spoken
    SrAssertSpeech(speech::SrAssertSpeechArgs),
    /// Create a new agent-owned browser profile directory
    ProfileCreate(browser_profile::ProfileCreateArgs),
    /// Start login continuation: open URL in agent-owned profile for user auth
    ProfileLogin(browser_profile::ProfileLoginArgs),
    /// Run as an MCP stdio server for desktop automation tools
    McpServer(mcp_server::McpServerArgs),
    /// Revoke every desktop capability and refuse desktop input until
    /// `ah desktop resume` (the kill switch of DMI-AREQ1)
    StopAll(daemon_input::KillSwitchArgs),
    /// Re-enable desktop input after `ah desktop stop-all`
    Resume(daemon_input::KillSwitchArgs),
    /// Hidden lifecycle host process used by `session new`.
    #[command(name = "internal-session-host", hide = true)]
    InternalSessionHost(session::InternalSessionHostArgs),
    /// Run an application under the Linux AT-SPI WebDriver service.
    WebdriverRun(webdriver::WebdriverRunArgs),
}
