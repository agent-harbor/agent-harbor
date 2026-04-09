// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah use desktop doctor` — probe the host for desktop-automation capabilities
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
    let has_ffmpeg = has_binary("ffmpeg");
    let has_tesseract = has_binary("tesseract");
    let has_rustdesk = has_binary("rustdesk");

    let compositor_ok = has_sway
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some();

    let caps = vec![
        // tree.read — requires AT-SPI + Appium
        build_entry(
            "tree.read",
            &[
                ("atspi-2", has_atspi),
                ("appium", has_appium),
                ("node", has_node),
            ],
        ),
        // tree.write — same requirements as tree.read
        build_entry(
            "tree.write",
            &[
                ("atspi-2", has_atspi),
                ("appium", has_appium),
                ("node", has_node),
            ],
        ),
        // script — requires compositor + node
        build_entry(
            "script",
            &[("compositor", compositor_ok), ("node", has_node)],
        ),
        // screenshot — requires compositor
        build_entry("screenshot", &[("compositor", compositor_ok)]),
        // recording — requires compositor + ffmpeg
        build_entry(
            "recording",
            &[("compositor", compositor_ok), ("ffmpeg", has_ffmpeg)],
        ),
        // ocr — requires tesseract
        build_entry("ocr", &[("tesseract", has_tesseract)]),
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
