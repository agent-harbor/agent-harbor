// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser installation and cookie-store discovery for session acquisition.
//!
//! The Linux backend uses `rookie`'s browser path metadata as the source of
//! truth for supported browser layouts, then augments that with Agent Harbor's
//! own survey model: executable/version detection, default-browser resolution,
//! profile enumeration, OSCrypt classification, and import capability flags.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

#[cfg(target_os = "linux")]
mod linux;
mod macos;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserId {
    Chrome,
    Chromium,
    Edge,
    Brave,
    Firefox,
    Safari,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrowserFamily {
    Chromium,
    Firefox,
    Safari,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinuxKeyringBackend {
    GnomeLibsecret,
    Kwallet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CookieStoreScheme {
    ChromiumBasic,
    ChromiumV11 {
        #[serde(skip_serializing_if = "Option::is_none")]
        keyring: Option<LinuxKeyringBackend>,
    },
    ChromiumMacosKeychain,
    FirefoxSqlitePlaintext,
    SafariBinaryCookies,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportBlocker {
    KeyringUnavailable,
    V11WithoutSecret,
    FullDiskAccessRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCapability {
    pub can_import: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<ImportBlocker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserProfileSurvey {
    pub profile_name: String,
    pub profile_dir: PathBuf,
    pub cookie_store_path: PathBuf,
    pub oscrypt: CookieStoreScheme,
    pub import_capability: ImportCapability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSurveyEntry {
    pub id: BrowserId,
    pub family: BrowserFamily,
    pub display_name: String,
    pub binary_path: PathBuf,
    pub version: String,
    pub is_default: bool,
    pub profiles: Vec<BrowserProfileSurvey>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSurvey {
    pub browsers: Vec<BrowserSurveyEntry>,
}

#[derive(Debug, Error)]
pub enum DetectError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    /// A cookie store was refused by the untrusted-database hardening
    /// (`ah-foreign-sqlite`): it failed `quick_check`, or a setting did not
    /// take effect.
    #[error("foreign database error: {0}")]
    ForeignDb(#[from] ah_foreign_sqlite::ForeignSqliteError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("browser config error: {0}")]
    Config(String),
    /// The foreign-database helper reported this error, or could not run
    /// the read (`ah_foreign_helper`).
    #[error("{0}")]
    ForeignHelper(String),
}

/// The `ah foreign-helper` operation that reports whether a Chromium cookie
/// store holds `v11`-encrypted values ([`chromium_store_uses_v11`]).
pub const CHROMIUM_STORE_USES_V11_OPERATION: &str = "chromium-store-uses-v11";

/// Run a browser's `--version` probe, bounded by
/// [`ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT`].
///
/// A browser binary can start a window, wait on a profile lock or prompt for
/// an update instead of answering; past the limit it is killed (on Unix with
/// its process group) and the probe is an error naming the command line.
// Its callers are compiled, but unused, on platforms they do not detect.
#[allow(dead_code)]
pub(crate) fn probe_version_output(
    command: std::process::Command,
) -> Result<std::process::Output, DetectError> {
    ah_proc_contain::bounded_output::probe_output(
        command,
        ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT,
    )
    .map_err(|error| match error.source {
        ah_proc_contain::bounded_output::BoundedOutputError::Spawn(source) => {
            DetectError::Io(source)
        }
        _ => {
            tracing::warn!(error = %error, "browser version probe failed");
            DetectError::Config(error.to_string())
        }
    })
}

pub fn survey() -> Result<BrowserSurvey, DetectError> {
    #[cfg(target_os = "linux")]
    {
        linux::survey()
    }

    #[cfg(target_os = "macos")]
    {
        macos::survey()
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(DetectError::Config(
            "ah-browser-detect survey() is only implemented for Linux/macOS".to_string(),
        ))
    }
}

#[cfg(target_os = "linux")]
pub use linux::{
    KeyringProbe, KeyringProbeResult, LinuxDetectionContext, StaticKeyringProbe,
    survey_with_context,
};

pub use macos::{
    DefaultBrowserProbe, MacosDetectionContext, StaticDefaultBrowserProbe,
    survey_with_context as survey_with_macos_context,
};

/// Whether the Chromium cookie store at `cookie_db_path` holds a
/// `v11`-encrypted value among its first 32 encrypted ones. In a process that
/// installed a foreign-database helper the read runs there
/// ([`CHROMIUM_STORE_USES_V11_OPERATION`]).
///
/// # Errors
///
/// When the store cannot be opened or read, or the helper fails.
pub fn chromium_store_uses_v11(cookie_db_path: &std::path::Path) -> Result<bool, DetectError> {
    ah_foreign_helper::run_or_inline(
        CHROMIUM_STORE_USES_V11_OPERATION,
        cookie_db_path.to_path_buf(),
        |path| chromium_store_uses_v11_in_process(&path),
    )
}

impl From<ah_foreign_helper::HelperError> for DetectError {
    fn from(error: ah_foreign_helper::HelperError) -> Self {
        DetectError::ForeignHelper(error.to_string())
    }
}

/// [`chromium_store_uses_v11`] in this process: what the helper runs.
///
/// # Errors
///
/// When the store cannot be opened or read.
pub fn chromium_store_uses_v11_in_process(
    cookie_db_path: &std::path::Path,
) -> Result<bool, DetectError> {
    // A browser's store is a foreign file: open it with the untrusted-database
    // hardening, creating and writing no file in the profile.
    let conn = ah_foreign_sqlite::open_foreign_sqlite(
        cookie_db_path,
        ah_foreign_sqlite::ForeignOpenOptions::new().without_side_files(),
    )?;
    let mut stmt = conn.prepare(
        "SELECT encrypted_value FROM cookies WHERE length(encrypted_value) > 0 LIMIT 32",
    )?;
    let mut rows = stmt.query([])?;
    let mut saw_v11 = false;
    while let Some(row) = rows.next()? {
        let encrypted: Vec<u8> = row.get(0)?;
        if encrypted.starts_with(b"v11") {
            saw_v11 = true;
        }
    }
    Ok(saw_v11)
}
