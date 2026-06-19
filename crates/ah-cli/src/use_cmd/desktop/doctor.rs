// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop doctor` — probe the host for desktop-automation capabilities
//! and report them in the provisional capability schema keyed by
//! `{host, executionMode, feature}`.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use anyhow::Result;
use clap::Args;
use serde::Serialize;
#[cfg(target_os = "linux")]
use std::process::Command;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

#[derive(Args, Clone, Debug)]
pub struct DoctorArgs {
    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Capability schema types
// ---------------------------------------------------------------------------

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityReport {
    pub host: String,
    pub execution_mode: String,
    pub capabilities: Vec<CapabilityEntry>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEntry {
    pub feature: String,
    pub state: CapabilityState,
    pub requires: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityState {
    Supported,
    Available,
    Degraded,
    Unavailable,
}

impl std::fmt::Display for CapabilityState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Supported => write!(f, "supported"),
            Self::Available => write!(f, "available"),
            Self::Degraded => write!(f, "degraded"),
            Self::Unavailable => write!(f, "unavailable"),
        }
    }
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// Check whether a binary is reachable on `$PATH`.
#[cfg(target_os = "linux")]
fn has_binary(name: &str) -> bool {
    which::which(name).is_ok()
}

#[cfg(target_os = "linux")]
fn ffmpeg_supports_input_format(format: &str) -> bool {
    let output = match Command::new("ffmpeg").args(["-hide_banner", "-formats"]).output() {
        Ok(output) => output,
        Err(_) => return false,
    };
    let mut formats = String::from_utf8_lossy(&output.stdout).into_owned();
    formats.push_str(&String::from_utf8_lossy(&output.stderr));
    ffmpeg_formats_contain_input(&formats, format)
}

#[cfg(target_os = "linux")]
fn ffmpeg_formats_contain_input(formats: &str, format: &str) -> bool {
    formats.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let Some(flags) = fields.next() else {
            return false;
        };
        flags.contains('D') && fields.any(|field| field == format)
    })
}

#[cfg(target_os = "linux")]
fn appium_has_linux_driver() -> bool {
    let output = match Command::new("appium")
        .args(["driver", "list", "--installed", "--json"])
        .output()
    {
        Ok(output) => output,
        Err(_) => return false,
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    appium_driver_list_has_linux_driver(&stdout)
}

#[cfg(target_os = "linux")]
fn appium_driver_list_has_linux_driver(json: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    value.as_object().is_some_and(|drivers| drivers.contains_key("linux"))
}

#[cfg(target_os = "linux")]
fn has_linux_desktop_webdriver_runtime() -> bool {
    appium_has_linux_driver()
}

#[cfg(target_os = "linux")]
fn appium_default_endpoint_reachable() -> bool {
    let Ok(addr) = "127.0.0.1:4723".parse() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(250)).is_ok()
}

// ---------------------------------------------------------------------------
// Report builder
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn build_linux_report() -> CapabilityReport {
    let host = "linux".to_string();
    let execution_mode =
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
            "nested".to_string()
        } else {
            "headless".to_string()
        };

    let has_sway = has_binary("sway");
    let has_atspi = Command::new("pkg-config")
        .args(["--exists", "atspi-2"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let has_node = has_binary("node");
    let has_appium = has_binary("appium");
    let has_linux_desktop_webdriver = has_linux_desktop_webdriver_runtime();
    let appium_server_running = appium_default_endpoint_reachable();
    let has_ffmpeg = has_binary("ffmpeg");
    let has_grim = has_binary("grim");
    let has_screenshot_capture =
        has_grim || (has_ffmpeg && ffmpeg_supports_input_format("x11grab"));
    let has_tesseract = has_binary("tesseract");
    let has_rustdesk = has_binary("rustdesk");
    let has_wf_recorder = has_binary("wf-recorder");

    let compositor_ok = has_sway
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some();

    let caps = vec![
        // tree.read — requires AT-SPI + Appium
        build_tree_entry(
            "tree.read",
            has_atspi,
            has_appium,
            has_linux_desktop_webdriver,
            appium_server_running,
            has_node,
        ),
        // tree.write — same requirements as tree.read
        build_tree_entry(
            "tree.write",
            has_atspi,
            has_appium,
            has_linux_desktop_webdriver,
            appium_server_running,
            has_node,
        ),
        // script — requires compositor + node
        build_entry(
            "script",
            &[("compositor", compositor_ok), ("node", has_node)],
        ),
        // screenshot — requires compositor plus a capture backend implemented
        // by `ah desktop screenshot`.
        build_entry(
            "screenshot",
            &[
                ("compositor", compositor_ok),
                ("grim-or-ffmpeg-x11grab", has_screenshot_capture),
            ],
        ),
        // recording — implemented through wf-recorder.
        build_entry(
            "recording",
            &[
                ("compositor", compositor_ok),
                ("wf-recorder", has_wf_recorder),
            ],
        ),
        // ocr — captures a screenshot first, then runs tesseract.
        build_entry(
            "ocr",
            &[
                ("tesseract", has_tesseract),
                ("grim-or-ffmpeg-x11grab", has_screenshot_capture),
            ],
        ),
        // screen_reader — requires AT-SPI
        build_entry("screen_reader", &[("atspi-2", has_atspi)]),
        // remote_view — requires rustdesk
        build_entry("remote_view", &[("rustdesk", has_rustdesk)]),
        // browser_profile_login — requires compositor + node
        build_entry(
            "browser_profile_login",
            &[("compositor", compositor_ok), ("node", has_node)],
        ),
    ];

    CapabilityReport {
        host,
        execution_mode,
        capabilities: caps,
    }
}

#[cfg(target_os = "linux")]
fn build_tree_entry(
    feature: &str,
    has_atspi: bool,
    has_appium: bool,
    has_appium_linux_driver: bool,
    appium_server_running: bool,
    has_node: bool,
) -> CapabilityEntry {
    build_entry(
        feature,
        &[
            ("atspi-2", has_atspi),
            ("appium", has_appium),
            ("appium-linux-driver", has_appium_linux_driver),
            ("appium-server", appium_server_running),
            ("node", has_node),
        ],
    )
}

#[cfg(target_os = "linux")]
fn build_entry(feature: &str, deps: &[(&str, bool)]) -> CapabilityEntry {
    let missing: Vec<String> =
        deps.iter().filter(|(_, ok)| !ok).map(|(name, _)| name.to_string()).collect();

    let requires: Vec<String> = deps.iter().map(|(name, _)| name.to_string()).collect();

    if missing.is_empty() {
        CapabilityEntry {
            feature: feature.to_string(),
            state: CapabilityState::Available,
            requires,
            reason_code: None,
            details: None,
        }
    } else {
        CapabilityEntry {
            feature: feature.to_string(),
            state: CapabilityState::Unavailable,
            requires,
            reason_code: Some("missing_dependency".to_string()),
            details: Some(format!("Missing: {}", missing.join(", "))),
        }
    }
}

// ---------------------------------------------------------------------------
// Human-readable rendering
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn render_human(report: &CapabilityReport) {
    println!("Desktop Automation Doctor");
    println!("========================");
    println!("Host:            {}", report.host);
    println!("Execution mode:  {}", report.execution_mode);
    println!();
    println!("{:<25} {:<14} DETAILS", "FEATURE", "STATE");
    println!("{}", "-".repeat(70));
    for cap in &report.capabilities {
        let details = cap.details.as_deref().or(cap.reason_code.as_deref()).unwrap_or("");
        println!("{:<25} {:<14} {}", cap.feature, cap.state, details);
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

impl DoctorArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            if self.json {
                let report = CapabilityReport {
                    host: std::env::consts::OS.to_string(),
                    execution_mode: "native".to_string(),
                    capabilities: vec![],
                };
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                eprintln!("Desktop automation doctor is currently only supported on Linux.");
            }
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        {
            let report = build_linux_report();
            if self.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                render_human(&report);
            }
            Ok(())
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_formats_parser_requires_input_demuxer_token() {
        let formats = "\
 D  x11grab         X11 screen capture\n\
 E  image2          image2 sequence\n\
 D  kmsgrab         KMS screen capture\n";

        assert!(ffmpeg_formats_contain_input(formats, "x11grab"));
        assert!(ffmpeg_formats_contain_input(formats, "kmsgrab"));
        assert!(
            !ffmpeg_formats_contain_input(formats, "image2"),
            "encoders alone cannot satisfy screenshot capture"
        );
        assert!(
            !ffmpeg_formats_contain_input(formats, "grab"),
            "format matching must use exact tokens, not substrings"
        );
    }

    #[test]
    fn appium_driver_parser_requires_linux_driver_key() {
        assert!(appium_driver_list_has_linux_driver(
            r#"{"linux":{"pkgName":"selenium-webdriver-at-spi"}}"#
        ));
        assert!(
            !appium_driver_list_has_linux_driver("{}"),
            "an installed Appium binary without the Linux driver is not usable for tree commands"
        );
        assert!(!appium_driver_list_has_linux_driver("not json"));
    }

    #[test]
    fn tree_dependencies_report_linux_atspi_runtime_name() {
        let entry = build_tree_entry("tree.read", true, true, false, false, true);

        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(
            entry.details.as_deref(),
            Some("Missing: appium-linux-driver, appium-server")
        );
        assert!(
            !entry.requires.iter().any(|dep| dep == "selenium-webdriver-at-spi"),
            "doctor output should not treat the standalone AT-SPI runner as an Appium driver"
        );
    }

    #[test]
    fn tree_dependencies_require_appium_linux_driver_even_when_server_runs() {
        let entry = build_tree_entry("tree.read", true, true, false, true, true);

        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(
            entry.details.as_deref(),
            Some("Missing: appium-linux-driver"),
            "a reachable Appium server is not enough unless the linux automation driver is installed"
        );
    }

    #[test]
    fn build_entry_reports_all_missing_dependencies() {
        let entry = build_entry(
            "screenshot",
            &[("compositor", true), ("grim-or-ffmpeg-x11grab", false)],
        );

        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason_code.as_deref(), Some("missing_dependency"));
        assert_eq!(
            entry.details.as_deref(),
            Some("Missing: grim-or-ffmpeg-x11grab")
        );
    }
}
