// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **Screen capture** section of `ah health` (SDS27, deliverable 4).
//!
//! `specs/Sensitive-Data-Sources.md` § "Display is disclosure": "OS capture
//! permissions differ. macOS requires the Screen Recording permission (TCC)
//! for any process that captures other apps' windows … Wayland compositors
//! require a portal consent dialog per capture session. Windows and X11 have
//! no such gate: any process of the user can capture the screen silently.
//! Budgets, masking and audit are therefore the controls that apply on every
//! platform. The OS permission is an extra obstacle where it exists, and
//! `ah health` reports which applies."
//!
//! This section reports **which gate applies on this host**, so the user knows
//! whether the OS adds any obstacle to silent screen capture beyond Agent
//! Harbor's own budgets, masking and audit. The decision is a pure function of
//! the platform and the session environment, so it is tested without a display.
//!
//! What is landed here is the Linux branch (Wayland portal vs. none on X11),
//! detected from the session environment and the presence of a desktop portal
//! that implements `org.freedesktop.portal.ScreenCast`. The macOS branch names
//! the TCC gate but does not yet read the actual Screen Recording permission
//! state (that needs the TCC APIs); the Windows branch reports that no gate
//! exists. Both are marked outstanding in the SDS27 milestone.

use serde::Serialize;
use std::fmt::Write as _;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use std::path::Path;
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
use std::path::PathBuf;

/// The kind of OS gate on screen capture that applies on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ScreenCaptureGate {
    /// macOS: the Screen Recording permission (TCC) is required and the user
    /// sees and grants it.
    Tcc,
    /// A Wayland compositor: a portal consent dialog is required per capture
    /// session, and a portal that implements it is present.
    WaylandPortal,
    /// No OS gate: any process of the user can capture the screen silently
    /// (X11, and Windows). Only Agent Harbor's budgets, masking and audit
    /// apply.
    None,
    /// The session kind (or a Wayland portal's presence) could not be
    /// established, so no claim is made about an OS gate.
    Unknown,
}

impl ScreenCaptureGate {
    /// A stable label for JSON and tests.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Tcc => "tcc",
            Self::WaylandPortal => "wayland-portal",
            Self::None => "none",
            Self::Unknown => "unknown",
        }
    }

    /// A one-line description of what the gate means for the user.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Tcc => {
                "macOS requires the Screen Recording permission; the user grants it and sees it"
            }
            Self::WaylandPortal => {
                "Wayland requires a portal consent dialog for each screen-capture session"
            }
            Self::None => "no OS gate: any process of the user can capture the screen silently",
            Self::Unknown => "the OS screen-capture gate could not be determined on this host",
        }
    }
}

/// The desktop session kind, as the Linux branch reads it from the
/// environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionKind {
    // Detected only by the Linux branch; the other platforms' builds name them
    // in the shared gate table and its tests.
    #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
    Wayland,
    #[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
    X11,
    Unknown,
}

/// The target OS family the gate is chosen for. Carried explicitly so the
/// decision is a pure function the tests can drive for every platform. The
/// non-host variants are constructed only on their own platform (and in the
/// cross-platform tests), so they read as dead on any single host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum OsFamily {
    Linux,
    MacOs,
    Windows,
}

/// The gate that applies, as a pure function of the platform and (on Linux)
/// the session kind and whether a screen-capture portal is present.
///
/// - macOS: always the TCC Screen Recording permission.
/// - Windows: no gate.
/// - Linux + Wayland + a portal present: the Wayland portal.
/// - Linux + Wayland + no portal: unknown (capture is compositor-specific and
///   we make no silent-capture claim rather than assert "none").
/// - Linux + X11: no gate.
/// - Linux + an unknown session: unknown.
pub(crate) fn gate_for(
    os: OsFamily,
    session: SessionKind,
    portal_present: bool,
) -> ScreenCaptureGate {
    match os {
        OsFamily::MacOs => ScreenCaptureGate::Tcc,
        OsFamily::Windows => ScreenCaptureGate::None,
        OsFamily::Linux => match session {
            SessionKind::Wayland if portal_present => ScreenCaptureGate::WaylandPortal,
            SessionKind::Wayland => ScreenCaptureGate::Unknown,
            SessionKind::X11 => ScreenCaptureGate::None,
            SessionKind::Unknown => ScreenCaptureGate::Unknown,
        },
    }
}

/// The desktop portal D-Bus service file name, whose presence in a data
/// directory is evidence that a portal (which carries the ScreenCast
/// interface) is installed. Matched without contacting the session bus, which
/// `ah health` must not do.
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
const PORTAL_SERVICE_FILE: &str = "org.freedesktop.portal.Desktop.service";

/// Whether a desktop portal service file is present under any of `data_dirs`
/// (each `<dir>/dbus-1/services/<service>`). Pure over its input so a test can
/// point it at an invented directory tree rather than the host's.
#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
pub(crate) fn portal_present_in(data_dirs: &[PathBuf]) -> bool {
    data_dirs.iter().any(|dir| {
        let path = dir.join("dbus-1").join("services").join(PORTAL_SERVICE_FILE);
        path.exists()
    })
}

/// The XDG data directories a portal could be installed in, from the
/// environment, with the spec's defaults filled in
/// (<https://specifications.freedesktop.org/basedir-spec/latest/>). Reads only
/// environment variables, never the display or the session bus.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn xdg_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(Path::new(&home).join(".local").join("share"));
    }
    let system = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for dir in std::env::split_paths(&system) {
        if !dir.as_os_str().is_empty() {
            dirs.push(dir);
        }
    }
    dirs
}

/// The desktop session kind, from `XDG_SESSION_TYPE` with `WAYLAND_DISPLAY` as
/// a fallback hint. Reads only environment variables.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn detect_session() -> SessionKind {
    match std::env::var("XDG_SESSION_TYPE").ok().as_deref().map(str::trim) {
        Some("wayland") => SessionKind::Wayland,
        Some("x11") => SessionKind::X11,
        _ => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                SessionKind::Wayland
            } else if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
                SessionKind::X11
            } else {
                SessionKind::Unknown
            }
        }
    }
}

/// The `screen_capture` JSON object and the Screen capture section's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ScreenCaptureReport {
    /// The gate that applies on this host (`tcc`, `wayland-portal`, `none`,
    /// `unknown`).
    pub gate: ScreenCaptureGate,
    /// A one-line description of the gate.
    pub description: &'static str,
    /// The platform the gate was chosen for.
    pub platform: &'static str,
    /// On Linux: the session kind (`wayland`, `x11`, `unknown`); `None` off
    /// Linux.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<&'static str>,
    /// On a Wayland session: whether a screen-capture portal is present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portal_present: Option<bool>,
}

fn session_label(session: SessionKind) -> &'static str {
    match session {
        SessionKind::Wayland => "wayland",
        SessionKind::X11 => "x11",
        SessionKind::Unknown => "unknown",
    }
}

/// The Screen capture report for the running host.
pub(crate) fn collect() -> ScreenCaptureReport {
    #[cfg(target_os = "macos")]
    {
        // The gate is TCC; the actual permission state is not yet read (SDS27
        // Outstanding Tasks).
        build_report(OsFamily::MacOs, SessionKind::Unknown, false)
    }
    #[cfg(target_os = "windows")]
    {
        build_report(OsFamily::Windows, SessionKind::Unknown, false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let session = detect_session();
        let portal = matches!(session, SessionKind::Wayland) && portal_present_in(&xdg_data_dirs());
        build_report(OsFamily::Linux, session, portal)
    }
}

/// Build the report for an explicit platform and session, so the rendering is
/// tested without the host.
fn build_report(os: OsFamily, session: SessionKind, portal_present: bool) -> ScreenCaptureReport {
    let gate = gate_for(os, session, portal_present);
    let (platform, session_field, portal_field) = match os {
        OsFamily::Linux => (
            "linux",
            Some(session_label(session)),
            matches!(session, SessionKind::Wayland).then_some(portal_present),
        ),
        OsFamily::MacOs => ("macos", None, None),
        OsFamily::Windows => ("windows", None, None),
    };
    ScreenCaptureReport {
        gate,
        description: gate.description(),
        platform,
        session: session_field,
        portal_present: portal_field,
    }
}

/// The section as plain text.
pub(crate) fn format_human(report: &ScreenCaptureReport) -> String {
    let mut text = String::from("\nScreen capture\n");
    let _ = writeln!(
        text,
        "  {:<17}{} ({})",
        "os gate",
        report.gate.label(),
        report.description
    );
    if let Some(session) = report.session {
        let _ = writeln!(text, "  {:<17}{}", "session", session);
    }
    if let Some(present) = report.portal_present {
        let _ = writeln!(
            text,
            "  {:<17}{}",
            "capture portal",
            if present { "present" } else { "absent" }
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_is_a_pure_function_of_platform_and_session() {
        // macOS always gates on TCC; Windows never gates.
        assert_eq!(
            gate_for(OsFamily::MacOs, SessionKind::Unknown, false),
            ScreenCaptureGate::Tcc
        );
        assert_eq!(
            gate_for(OsFamily::Windows, SessionKind::Unknown, false),
            ScreenCaptureGate::None
        );
        // Linux: Wayland with a portal gates on the portal; X11 does not.
        assert_eq!(
            gate_for(OsFamily::Linux, SessionKind::Wayland, true),
            ScreenCaptureGate::WaylandPortal
        );
        assert_eq!(
            gate_for(OsFamily::Linux, SessionKind::X11, true),
            ScreenCaptureGate::None
        );
        // Wayland without a portal present, or an unknown session, makes no
        // "none" claim: it is unknown, not silently-capturable.
        assert_eq!(
            gate_for(OsFamily::Linux, SessionKind::Wayland, false),
            ScreenCaptureGate::Unknown
        );
        assert_eq!(
            gate_for(OsFamily::Linux, SessionKind::Unknown, true),
            ScreenCaptureGate::Unknown
        );
    }

    #[test]
    fn a_portal_service_file_is_detected_under_a_data_dir() {
        let temp = tempfile::tempdir().expect("tempdir");
        let services = temp.path().join("dbus-1").join("services");
        std::fs::create_dir_all(&services).expect("mkdir");
        assert!(
            !portal_present_in(&[temp.path().to_path_buf()]),
            "absent before the file exists"
        );
        std::fs::write(services.join(PORTAL_SERVICE_FILE), b"[D-BUS Service]\n").expect("write");
        assert!(
            portal_present_in(&[temp.path().to_path_buf()]),
            "present once the service file is there"
        );
        // An unrelated directory does not report a portal.
        assert!(!portal_present_in(&[temp.path().join("elsewhere")]));
    }

    #[test]
    fn the_linux_report_names_the_session_and_portal() {
        let report = build_report(OsFamily::Linux, SessionKind::Wayland, true);
        assert_eq!(report.gate, ScreenCaptureGate::WaylandPortal);
        assert_eq!(report.platform, "linux");
        assert_eq!(report.session, Some("wayland"));
        assert_eq!(report.portal_present, Some(true));
        let text = format_human(&report);
        assert!(text.contains("Screen capture\n"), "{text}");
        assert!(text.contains("wayland-portal"), "{text}");
        assert!(text.contains("capture portal"), "{text}");

        // X11 reports no gate and no portal line.
        let x11 = build_report(OsFamily::Linux, SessionKind::X11, false);
        assert_eq!(x11.gate, ScreenCaptureGate::None);
        assert_eq!(x11.portal_present, None);
        assert!(!format_human(&x11).contains("capture portal"));
    }

    #[test]
    fn json_carries_the_gate_and_platform() {
        let json = serde_json::to_value(build_report(OsFamily::MacOs, SessionKind::Unknown, false))
            .expect("serialize");
        assert_eq!(json["gate"], "tcc");
        assert_eq!(json["platform"], "macos");
        assert!(json.get("session").is_none(), "no session field off Linux");

        let linux = serde_json::to_value(build_report(OsFamily::Linux, SessionKind::Wayland, true))
            .expect("serialize");
        assert_eq!(linux["gate"], "wayland-portal");
        assert_eq!(linux["portal_present"], true);
    }
}
