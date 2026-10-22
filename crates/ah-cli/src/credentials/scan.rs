// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials scan --browsers`: the CLI face of the read-only personal
//! browser survey in `browser_credentials_migration::scan`.
//!
//! This module only resolves where to look and renders the report; all
//! discovery and detection lives in the library so other front ends (the
//! WebUI onboarding wizard, `import --from-browser`) reuse it. Output format:
//! `specs/CLI/credentials.md` § "ah credentials scan".
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use anyhow::{Context as _, Result, bail};
use browser_credentials_migration::BrowserLocations;
use browser_credentials_migration::scan::{BrowserScanReport, scan_browsers};
use chrono::Utc;
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr as _;

/// Environment variable overriding the home directory browser locations are
/// resolved under (the `--browser-home` flag wins over it).
pub const BROWSER_HOME_ENV: &str = "AH_PERSONAL_BROWSER_HOME";

/// Parsed `ah credentials scan` arguments.
#[derive(Debug, Clone)]
pub struct ScanArgs {
    /// `--browsers`: scan personal browsers.
    pub browsers: bool,
    /// `--browser-home <DIR>`.
    pub browser_home: Option<PathBuf>,
    /// Emit JSON instead of the table.
    pub json: bool,
}

/// Run `ah credentials scan` and print the report.
pub fn run_scan(args: ScanArgs) -> Result<()> {
    if !args.browsers {
        bail!("nothing to scan: pass --browsers (`ah credentials scan --browsers`)");
    }
    let env_home = std::env::var_os(BROWSER_HOME_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let locations = resolve_locations(args.browser_home.or(env_home))?;
    let report = scan_browsers(&locations, Utc::now());

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render_table(&report, &locations));
    }
    Ok(())
}

/// Build the scan's [`BrowserLocations`]: under the override when one is
/// given (it must be an existing directory), otherwise from the process
/// environment.
pub fn resolve_locations(browser_home: Option<PathBuf>) -> Result<BrowserLocations> {
    match browser_home {
        Some(home) => {
            let metadata = std::fs::metadata(&home)
                .with_context(|| format!("browser home {} does not exist", home.display()))?;
            if !metadata.is_dir() {
                bail!("browser home {} is not a directory", home.display());
            }
            Ok(BrowserLocations::under_home(home))
        }
        None => BrowserLocations::from_process_env()
            .context("cannot determine the home directory (HOME is unset); pass --browser-home"),
    }
}

/// The kebab-case serde name of a report enum (`ai-provider`, `active`, …).
fn wire_name(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Render the human table: one row per detected `(browser, profile, service)`,
/// one `(none)` row per profile without sessions, then the issues.
pub fn render_table(report: &BrowserScanReport, locations: &BrowserLocations) -> String {
    const HEADER: [&str; 8] = [
        "BROWSER",
        "PROFILE",
        "NAME",
        "EMAIL",
        "SERVICE",
        "CATEGORY",
        "STATE",
        "MIGRATABILITY",
    ];
    if report.browsers.is_empty() {
        return format!(
            "No personal browser profiles found under {}.\n",
            locations.home().display()
        );
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut issues: Vec<String> = Vec::new();
    for browser in &report.browsers {
        issues.extend(browser.issues.iter().map(|issue| format!("{}: {issue}", browser.name)));
        for profile in &browser.profiles {
            let identity = [
                browser.name.clone(),
                if profile.is_default {
                    format!("{} *", profile.dir)
                } else {
                    profile.dir.clone()
                },
                profile.display_name.clone().unwrap_or_else(|| "-".to_string()),
                profile.email.clone().unwrap_or_else(|| "-".to_string()),
            ];
            if profile.sessions.is_empty() {
                let mut row = identity.to_vec();
                row.push("(none)".to_string());
                rows.push(row);
            }
            for session in &profile.sessions {
                let mut row = identity.to_vec();
                row.push(session.service.clone());
                row.push(wire_name(&session.category));
                row.push(wire_name(&session.state));
                row.push(wire_name(&session.migratability));
                rows.push(row);
            }
            issues.extend(
                profile
                    .issues
                    .iter()
                    .map(|issue| format!("{} / {}: {issue}", browser.name, profile.dir)),
            );
        }
    }

    let mut widths: Vec<usize> = HEADER.iter().map(|h| h.width()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.width());
        }
    }
    let format_row = |cells: &[String]| -> String {
        let mut line = String::new();
        for (i, cell) in cells.iter().enumerate() {
            line.push_str(cell);
            if i + 1 < cells.len() {
                line.push_str(&" ".repeat(widths[i] - cell.width() + 2));
            }
        }
        line.push('\n');
        line
    };

    let mut out = format_row(&HEADER.map(str::to_owned));
    for row in &rows {
        out.push_str(&format_row(row));
    }
    if !issues.is_empty() {
        out.push_str("issues:\n");
        for issue in issues {
            out.push_str(&format!("  {issue}\n"));
        }
    }
    out
}
