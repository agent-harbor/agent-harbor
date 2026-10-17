// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser engine selection for `ah ask --browser`.
//!
//! By default `ah ask` drives the Electron-hosted automated browser. The
//! `--browser <name|path>` flag opts into driving a REAL system Chromium via
//! Playwright/CDP instead: a real Chromium has a normal fingerprint and reads
//! the managed profile's cookies natively, which clears Cloudflare bot
//! challenges that the Electron browser trips on ChatGPT.
//!
//! This module resolves the `--browser` value (a known browser name or an
//! absolute path to an executable) to a concrete executable path. The chosen
//! executable and the managed chromium user-data-dir are then plumbed through
//! to the Electron automation server as an engine directive.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// Which browser engine drives the automation for a query.
#[derive(Debug, Clone, Default)]
pub(crate) enum BrowserEngine {
    /// Default: the Electron-hosted automated browser (BrowserWindow + CDP).
    #[default]
    Electron,
    /// A real system Chromium launched by the automation server and driven via
    /// Playwright. `executable_path` is the resolved browser binary.
    Chromium { executable_path: PathBuf },
}

impl BrowserEngine {
    /// Resolve the `--browser` flag value to a concrete engine.
    ///
    /// `None` selects the Electron default. A value is either:
    /// - a known browser NAME (`chromium`, `chrome`, `google-chrome`, `brave`,
    ///   `edge`), resolved to an executable on `PATH`, or
    /// - an absolute path to an executable (used directly if it exists and is
    ///   executable).
    pub(crate) fn resolve(value: Option<&str>) -> Result<Self> {
        let Some(value) = value else {
            return Ok(BrowserEngine::Electron);
        };
        let value = value.trim();
        if value.is_empty() {
            return Ok(BrowserEngine::Electron);
        }

        // An explicit path (absolute, or containing a separator) is used as-is.
        let looks_like_path =
            value.contains(std::path::MAIN_SEPARATOR) || Path::new(value).is_absolute();
        let executable_path = if looks_like_path {
            let path = PathBuf::from(value);
            if !path.exists() {
                bail!(
                    "--browser executable path does not exist: {}",
                    path.display()
                );
            }
            if !is_executable(&path) {
                bail!(
                    "--browser path is not an executable file: {}",
                    path.display()
                );
            }
            path
        } else {
            resolve_browser_name(value)?
        };

        Ok(BrowserEngine::Chromium { executable_path })
    }

    /// The resolved executable path when driving a real Chromium, if any.
    pub(crate) fn chromium_executable(&self) -> Option<&Path> {
        match self {
            BrowserEngine::Chromium { executable_path } => Some(executable_path.as_path()),
            BrowserEngine::Electron => None,
        }
    }
}

/// Resolve a known browser name to an executable on `PATH`.
///
/// Reuses the same Chromium-family candidate list as the login flow's
/// [`crate::browser_profiles::commands::find_chromium_binary`], but keyed by the
/// requested name so `--browser brave` doesn't silently pick Chrome.
fn resolve_browser_name(name: &str) -> Result<PathBuf> {
    let (candidates, macos_apps): (&[&str], &[&str]) = match name.to_lowercase().as_str() {
        "chromium" => (
            &["chromium", "chromium-browser"],
            &["/Applications/Chromium.app/Contents/MacOS/Chromium"],
        ),
        "chrome" | "google-chrome" => (
            &["google-chrome", "google-chrome-stable", "chrome"],
            &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"],
        ),
        "brave" | "brave-browser" => (
            &["brave-browser", "brave"],
            &["/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"],
        ),
        "edge" | "microsoft-edge" => (
            &["microsoft-edge", "microsoft-edge-stable"],
            &["/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
        ),
        other => {
            bail!(
                "unknown --browser name {other:?}; expected one of \
                 chromium, chrome, google-chrome, brave, edge, or an absolute path \
                 to an executable"
            );
        }
    };

    for candidate in candidates {
        if let Ok(path) = which::which(candidate) {
            return Ok(path);
        }
    }

    #[cfg(target_os = "macos")]
    for app_path in macos_apps {
        let path = PathBuf::from(app_path);
        if path.exists() && is_executable(&path) {
            return Ok(path);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = macos_apps;

    bail!(
        "could not find a {name} executable on PATH (tried {}). \
         Install it or pass an absolute path to --browser.",
        candidates.join(", ")
    )
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// The managed chromium `--user-data-dir` for a profile root, matching the
/// directory the login flow populates (`<profile>/browsers/chromium`). The
/// real Chromium reads its own cookies from here — no cookie priming needed.
pub(crate) fn managed_chromium_user_data_dir(profile_root: &Path) -> Result<PathBuf> {
    let chromium_dir = profile_root.join("browsers").join("chromium");
    if !chromium_dir.is_dir() {
        bail!(
            "managed chromium profile not found at {}. Run `ah browser-profiles login` \
             (or `ah use ... login`) first so the real Chromium has authenticated cookies.",
            chromium_dir.display()
        );
    }
    std::fs::canonicalize(&chromium_dir)
        .with_context(|| format!("failed to canonicalize {}", chromium_dir.display()))
}
