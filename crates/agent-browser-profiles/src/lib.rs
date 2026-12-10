// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform discovery and validation of agent browser profiles.
//!
//! This crate implements the minimal Agent Browser Profiles convention described in
//! `specs/Agent-Browsers/Agent-Browser-Profiles.md`. It provides:
//! - Base directory resolution with environment variable overrides.
//! - Profile name validation and default profile handling.
//! - Metadata loading/parsing (schemas v1 and v2) with validation of origins and usernames.
//! - In-place v1 -> v2 migration with conservative defaults (idempotent).
//! - Discovery helpers to locate profiles by login expectations (origin + username).
//!
//! ## Schema versioning
//!
//! - v1 files are accepted unchanged. When read into memory the v2 fields are
//!   populated with their defaults (empty maps / vectors / `None`).
//! - v2 files may populate any of the additional fields documented in
//!   `Agent-Browser-Profiles.md` § Schema v2.
//! - Files written via [`ProfileMetadata::write_to`] always emit
//!   `schemaVersion: 2`.
//! - Unknown top-level fields encountered when reading (including those from
//!   future schema versions such as v3) are preserved verbatim through a
//!   `#[serde(flatten)]` catch-all so that round-tripping through this crate
//!   never silently drops them.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use thiserror::Error;
use tracing::warn;
use url::Url;

pub mod site_modes;
pub mod site_pack_rules;
pub use site_modes::{
    SITE_MODES_KEY, SiteMode, SiteModesError, SitePolicy, load_profile_site_policy,
};

/// Environment variable that overrides the base directory containing all profiles.
pub const ENV_BASE_DIR: &str = "AGENT_BROWSER_PROFILES_DIR";
/// Environment variable that overrides the default profile name.
pub const ENV_DEFAULT_PROFILE: &str = "AGENT_BROWSER_PROFILE";
/// Reserved default profile name used when callers do not specify one.
pub const DEFAULT_PROFILE_NAME: &str = "default";
/// Metadata file name stored inside each profile directory.
pub const METADATA_FILE_NAME: &str = "metadata.json";

/// The grammar every Agent Harbor browser profile name follows: a lowercase
/// slug of 1-63 characters that may contain `@` and `.`, so a profile can be
/// named after the account's email address (`alice.example@example.test`).
/// [`validate_profile_name`] additionally rejects `..`, so a name is always a
/// single, non-traversing path component.
///
/// This is the single source of truth for the grammar. `ah browser-profiles
/// create` and every command that takes a profile name validate through
/// [`validate_profile_name`] (directly or via [`resolve_profile_dir`]); the
/// Electron automation host re-checks the profile directory it is handed with
/// the same literal, which a test in this crate keeps identical.
pub const PROFILE_NAME_PATTERN: &str = r"^[a-z0-9][a-z0-9-_@.]{0,62}$";

#[derive(Debug, Error)]
/// Errors that can occur while resolving or loading agent browser profiles.
pub enum ProfileError {
    /// Provided profile name does not satisfy the slug rules.
    #[error("invalid profile name '{0}' (expected lowercase slug matching {PROFILE_NAME_PATTERN})")]
    InvalidProfileName(String),
    /// Base directory override was set but invalid (non-absolute or empty).
    #[error("invalid {ENV_BASE_DIR} value '{0}' (must be an absolute path)")]
    InvalidBaseDir(String),
    /// Requested profile directory does not exist.
    #[error("profile directory not found: {0}")]
    ProfileDirMissing(PathBuf),
    /// Metadata file is missing for a profile.
    #[error("metadata file missing at {0}")]
    MetadataMissing(PathBuf),
    /// I/O error while reading metadata file.
    #[error("failed to read metadata at {path}: {source}")]
    MetadataIo {
        /// Path where I/O failed.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// JSON parse error while deserializing metadata.
    #[error("failed to parse metadata at {path}: {source}")]
    MetadataParse {
        /// Path of the file that failed to parse.
        path: PathBuf,
        /// Underlying serde error.
        source: serde_json::Error,
    },
    /// Validation error for metadata.
    #[error("metadata validation failed at {path}: {reason}")]
    MetadataInvalid {
        /// Path of the invalid metadata file.
        path: PathBuf,
        /// Human-readable validation failure.
        reason: String,
    },
    /// Generic filesystem error surfaced during discovery.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// A single login expectation entry describing which origin(s) and username a profile satisfies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoginExpectation {
    /// Allowed origins (scheme required). Example: `https://chatgpt.com`.
    pub origins: Vec<String>,
    /// Username expected to be logged in for these origins (optional for older profiles).
    #[serde(default)]
    pub username: Option<String>,
}

/// Latest persisted schema version emitted by [`ProfileMetadata::write_to`].
pub const CURRENT_SCHEMA_VERSION: u8 = 2;

/// Authentication method recorded for an origin in `authenticatedOrigins`.
///
/// Serialized as kebab-case to match the
/// `cookie-session` / `oauth-refresh` / `mfa-cached` values in the spec.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMethod {
    /// Authentication is held in browser cookies (typical web sign-in).
    CookieSession,
    /// Authentication uses an OAuth refresh token rotation.
    OauthRefresh,
    /// Multi-factor authentication has been recently completed and is cached.
    MfaCached,
}

/// Record of the last successful authentication against an origin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticatedOrigin {
    /// Wall-clock timestamp of the most recent successful authentication.
    pub last_authenticated_at: DateTime<Utc>,
    /// Method used to authenticate.
    pub method: AuthMethod,
    /// Best-effort hint about when the authentication may expire. Not a security boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_hint: Option<DateTime<Utc>>,
}

/// Identifies which third-party platform/account this profile represents.
///
/// Used by the Delegated Agent Layer and AMPA UI-automation adapters
/// to select a profile for a given platform binding.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformBinding {
    /// Platform key, e.g. `"mastodon"`, `"bluesky"`, `"imessage"`.
    pub platform: String,
    /// For federated platforms, the home instance (e.g. `"mastodon.social"`).
    /// `None` for non-federated platforms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// Stable account identifier (handle, username, DID, ...).
    pub account_identifier: String,
    /// Optional human-readable display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Browser viewport dimensions (CSS pixels).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Viewport {
    /// Width in CSS pixels.
    pub width: u32,
    /// Height in CSS pixels.
    pub height: u32,
}

/// Stable per-profile browser identity. Values should persist across
/// automation invocations; randomly varying them is a strong bot signal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Fingerprint {
    /// User-Agent header value reported to web servers.
    pub user_agent: String,
    /// Viewport dimensions.
    pub viewport: Viewport,
    /// Device scale factor (e.g. 1.0, 2.0 for HiDPI).
    #[serde(default = "default_device_scale_factor")]
    pub device_scale_factor: f32,
    /// Locale (BCP-47), e.g. `"en-US"`.
    pub locale: String,
    /// IANA timezone identifier, e.g. `"Europe/Berlin"`.
    pub timezone: String,
    /// `Accept-Language` header value.
    #[serde(default)]
    pub accept_language: String,
    /// `navigator.platform` value, e.g. `"Linux x86_64"`.
    pub platform: String,
}

fn default_device_scale_factor() -> f32 {
    1.0
}

/// Default human-cadence settings applied when a script omits per-call
/// options for `ah.type` / `ah.click` and the like.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct HumanCadenceDefaults {
    /// Defaults for keyboard typing pacing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing: Option<TypingCadenceOpts>,
    /// Defaults for mouse motion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse: Option<MouseMotionOpts>,
}

/// Serialization-level shape for typing cadence options stored in
/// `metadata.json`. Fields are optional so profile authors only populate
/// what they wish to override. This is not the runtime
/// `TypingCadence` consumed by the Electron host — a conversion lives
/// elsewhere.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct TypingCadenceOpts {
    /// Preset name: `"thoughtful"` | `"quick"` | `"texting"` | `"careful"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Target words per minute.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "targetWpm")]
    pub target_wpm: Option<f64>,
    /// Per-keystroke jitter as a fraction (0.0–1.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<f64>,
    /// Probability of inserting a thinking pause between words.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "pauseProbability"
    )]
    pub pause_probability: Option<f64>,
    /// Mean duration of a thinking pause (milliseconds).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "pauseDurationMs"
    )]
    pub pause_duration_ms: Option<f64>,
}

/// Serialization-level shape for mouse motion options stored in
/// `metadata.json`. Optional fields mirror those of the runtime mouse
/// motion primitive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct MouseMotionOpts {
    /// Motion curve: `"bezier"` | `"linear"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<String>,
    /// Probability that a move overshoots and corrects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overshoot_rate: Option<f64>,
    /// Approximate move duration (milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    /// Per-segment jitter as a fraction (0.0–1.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<f64>,
}

/// Parsed metadata stored in `<profile>/metadata.json`.
///
/// The in-memory representation always carries the full v2 surface, even
/// when read from a v1 file (the v2 fields default to empty / `None`).
/// Unknown top-level fields (e.g. from a future v3 file) are kept in
/// [`ProfileMetadata::extra`] and round-tripped on write.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileMetadata {
    /// Schema version. v1 (1) is accepted on read; writes always emit
    /// [`CURRENT_SCHEMA_VERSION`]. Higher versions are also accepted on
    /// read for forward compatibility (unknown fields are preserved).
    pub schema_version: u8,
    /// Redundant profile name stored for human inspection.
    pub profile_name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Creation timestamp (RFC3339).
    pub created_at: DateTime<Utc>,
    /// Last update timestamp (RFC3339).
    pub updated_at: DateTime<Utc>,
    /// Application and version that created this profile (e.g., ["app", "v1.2.3"]).
    pub created_by: Vec<String>,
    /// Login expectations used for discovery.
    #[serde(default)]
    pub login_expectations: Vec<LoginExpectation>,

    // --- v2 additions ---
    /// Tracks the last successful authentication per origin. Empty for
    /// v1-sourced metadata until populated by automation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub authenticated_origins: BTreeMap<String, AuthenticatedOrigin>,
    /// Which third-party platform(s) and account(s) this profile represents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platform_bindings: Vec<PlatformBinding>,
    /// Stable per-profile browser identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    /// Default human-cadence options applied when scripts omit per-call options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_cadence_defaults: Option<HumanCadenceDefaults>,

    /// Catch-all for unknown top-level fields encountered on read.
    /// Preserved on write so future schema versions round-trip cleanly.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for ProfileMetadata {
    fn default() -> Self {
        let now = Utc::now();
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            profile_name: String::new(),
            description: None,
            created_at: now,
            updated_at: now,
            created_by: Vec::new(),
            login_expectations: Vec::new(),
            authenticated_origins: BTreeMap::new(),
            platform_bindings: Vec::new(),
            fingerprint: None,
            human_cadence_defaults: None,
            extra: BTreeMap::new(),
        }
    }
}

/// The `metadata.json` key of [`SourceBrowserProfile`].
pub const SOURCE_BROWSER_PROFILE_KEY: &str = "sourceBrowserProfile";

/// Where a profile's cookies were last imported from: the
/// `sourceBrowserProfile` provenance block `ah browser-profiles import-cookies`
/// writes (`specs/Agent-Browsers/Agent-Browser-Profiles.md`, schema v2).
///
/// It is kept in [`ProfileMetadata::extra`] rather than as a typed field, so
/// metadata written before the block existed, and code that builds
/// [`ProfileMetadata`] literals, are unaffected; read and write it through
/// [`ProfileMetadata::source_browser_profile`] and
/// [`ProfileMetadata::set_source_browser_profile`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SourceBrowserProfile {
    /// The browser installation's display name (`Google Chrome`), as
    /// `import-cookies --from <browser>:<profile>` accepts it.
    pub browser_id: String,
    /// The source profile's name within the browser (`Default`).
    pub display_name: String,
    /// The source profile's directory on the importing device.
    pub profile_dir: String,
    /// `chromium` or `firefox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_family: Option<String>,
    /// Host name of the device that holds `profile_dir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// When the import ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_at: Option<DateTime<Utc>>,
}

impl ProfileMetadata {
    /// The recorded [`SourceBrowserProfile`], if any. A block that does not
    /// parse is treated as absent.
    pub fn source_browser_profile(&self) -> Option<SourceBrowserProfile> {
        self.extra
            .get(SOURCE_BROWSER_PROFILE_KEY)
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    /// Record (replace) the [`SourceBrowserProfile`] block.
    pub fn set_source_browser_profile(&mut self, source: &SourceBrowserProfile) {
        if let Ok(value) = serde_json::to_value(source) {
            self.extra.insert(SOURCE_BROWSER_PROFILE_KEY.to_string(), value);
        }
    }

    /// The profile's per-site modes (`siteModes`, BRW-AREQ3), validated.
    ///
    /// Like [`SourceBrowserProfile`], the block lives in
    /// [`ProfileMetadata::extra`], so it round-trips verbatim and older code
    /// that builds [`ProfileMetadata`] literals is unaffected. It is not
    /// checked by [`ProfileMetadata::validate`]: a malformed block must not
    /// make the profile unreadable for commands that never drive a page. The
    /// commands that enforce the modes (`ah browser`) call this and refuse
    /// the profile when it fails, so a typo never silently lifts a
    /// restriction.
    pub fn site_policy(&self) -> Result<SitePolicy, SiteModesError> {
        SitePolicy::from_config(self.extra.get(SITE_MODES_KEY))
    }

    /// Validate the metadata structure against the v1/v2 schema and naming rules.
    ///
    /// Higher schema versions (>= [`CURRENT_SCHEMA_VERSION`]) are accepted for
    /// forward compatibility — unknown fields are kept in
    /// [`ProfileMetadata::extra`].
    pub fn validate(&self, path: impl AsRef<Path>) -> Result<(), ProfileError> {
        if self.schema_version == 0 {
            return Err(ProfileError::MetadataInvalid {
                path: path.as_ref().to_path_buf(),
                reason: "schemaVersion must be >= 1".into(),
            });
        }

        validate_profile_name(&self.profile_name).map_err(|err| ProfileError::MetadataInvalid {
            path: path.as_ref().to_path_buf(),
            reason: err.to_string(),
        })?;

        for (idx, expectation) in self.login_expectations.iter().enumerate() {
            if expectation.origins.is_empty() {
                return Err(ProfileError::MetadataInvalid {
                    path: path.as_ref().to_path_buf(),
                    reason: format!("loginExpectations[{idx}].origins must not be empty"),
                });
            }

            for origin in &expectation.origins {
                Url::parse(origin).map_err(|parse_err| ProfileError::MetadataInvalid {
                    path: path.as_ref().to_path_buf(),
                    reason: format!(
                        "loginExpectations[{idx}].origins contains invalid URL '{origin}': {parse_err}"
                    ),
                })?;
            }
        }

        Ok(())
    }

    /// Read metadata from a path.
    ///
    /// Accepts v1 files unchanged (the v2 fields are populated with their
    /// defaults in memory) and v2/future-version files (forward compatible).
    /// The returned value is validated.
    pub fn read_from(path: impl AsRef<Path>) -> Result<Self, ProfileError> {
        load_metadata(path)
    }

    /// Write metadata to a path. Always emits `schemaVersion: 2` plus any
    /// preserved unknown fields in [`ProfileMetadata::extra`].
    ///
    /// Internally bumps `schema_version` to [`CURRENT_SCHEMA_VERSION`] when it
    /// is below v2, leaving higher versions untouched (so a file at v3 round-
    /// trips as v3).
    pub fn write_to(&self, path: impl AsRef<Path>) -> Result<(), ProfileError> {
        let mut out = self.clone();
        if out.schema_version < CURRENT_SCHEMA_VERSION {
            out.schema_version = CURRENT_SCHEMA_VERSION;
        }
        let json =
            serde_json::to_string_pretty(&out).map_err(|source| ProfileError::MetadataParse {
                path: path.as_ref().to_path_buf(),
                source,
            })?;
        fs::write(path.as_ref(), json).map_err(|source| ProfileError::MetadataIo {
            path: path.as_ref().to_path_buf(),
            source,
        })
    }

    /// In-place v1 -> v2 migration. Idempotent.
    ///
    /// - Bumps `schema_version` to [`CURRENT_SCHEMA_VERSION`] (only when it is
    ///   below v2, so re-running on a v2+ value is a no-op).
    /// - Leaves `authenticated_origins` empty (a cookie-jar heuristic is not
    ///   implementable from metadata alone; automation that authenticates can
    ///   populate this dictionary directly).
    /// - Leaves `platform_bindings` empty.
    /// - Synthesizes a conservative Linux default [`Fingerprint`] **only**
    ///   when no fingerprint is present (so a v1 file that already carried a
    ///   fingerprint preserves it).
    /// - Leaves `human_cadence_defaults` as `None` (consumers fall back to
    ///   built-in defaults).
    pub fn migrate_v1_to_v2(&mut self) {
        if self.schema_version < CURRENT_SCHEMA_VERSION {
            self.schema_version = CURRENT_SCHEMA_VERSION;
        }
        if self.fingerprint.is_none() {
            self.fingerprint = Some(synthesize_default_fingerprint());
        }
        // authenticated_origins, platform_bindings, human_cadence_defaults: left as-is.
    }

    /// Return true if this metadata declares a login expectation matching the origin (and optional username).
    pub fn matches_login(&self, origin: &Url, username: Option<&str>) -> bool {
        self.login_expectations.iter().any(|expectation| {
            let username_matches = match (&expectation.username, username) {
                (Some(expected), Some(needle)) => expected == needle,
                _ => true,
            };

            username_matches
                && expectation
                    .origins
                    .iter()
                    .filter_map(|entry| Url::parse(entry).ok())
                    .any(|entry| origin.origin() == entry.origin())
        })
    }
}

/// A discovered profile with its resolved path and parsed metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredProfile {
    /// Profile name (validated).
    pub name: String,
    /// Absolute path to the profile directory.
    pub path: PathBuf,
    /// Parsed metadata.
    pub metadata: ProfileMetadata,
}

/// Validate a profile name against the slug pattern and reserved keywords.
pub fn validate_profile_name(name: &str) -> Result<(), ProfileError> {
    if name == DEFAULT_PROFILE_NAME {
        return Ok(());
    }

    if name.contains("..") {
        return Err(ProfileError::InvalidProfileName(name.to_owned()));
    }

    let re = Regex::new(PROFILE_NAME_PATTERN).expect("regex is valid");
    if !re.is_match(name) {
        return Err(ProfileError::InvalidProfileName(name.to_owned()));
    }

    Ok(())
}

/// Resolve the base directory containing all profiles, honoring environment overrides.
pub fn resolve_base_dir() -> Result<PathBuf, ProfileError> {
    if let Some(override_path) = env::var_os(ENV_BASE_DIR) {
        let path = PathBuf::from(override_path);
        if path.is_absolute() {
            return Ok(path);
        }

        return Err(ProfileError::InvalidBaseDir(
            path.to_string_lossy().to_string(),
        ));
    }

    default_base_dir()
}

fn default_base_dir() -> Result<PathBuf, ProfileError> {
    #[cfg(target_os = "macos")]
    {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| ProfileError::InvalidBaseDir("HOME not set".into()))?;
        Ok(home.join("Library/Application Support/agent-browser-profiles"))
    }

    #[cfg(target_os = "windows")]
    {
        let appdata = env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| ProfileError::InvalidBaseDir("APPDATA not set".into()))?;
        Ok(appdata.join("agent-browser-profiles"))
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = env::var_os("XDG_DATA_HOME") {
            Ok(PathBuf::from(xdg).join("agent-browser-profiles"))
        } else {
            let home = env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or_else(|| ProfileError::InvalidBaseDir("HOME not set".into()))?;
            Ok(home.join(".local/share/agent-browser-profiles"))
        }
    }

    // Fallback for other Unix targets.
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| ProfileError::InvalidBaseDir("HOME not set".into()))?;
        Ok(home.join(".local/share/agent-browser-profiles"))
    }
}

/// Resolve the profile name using caller input, environment override, or the reserved default.
pub fn resolve_profile_name(input: Option<&str>) -> Result<String, ProfileError> {
    if let Some(name) = input {
        validate_profile_name(name)?;
        return Ok(name.to_owned());
    }

    if let Some(env_name) = env::var_os(ENV_DEFAULT_PROFILE) {
        let name_str = env_name.to_string_lossy().to_string();
        validate_profile_name(&name_str)?;
        return Ok(name_str);
    }

    Ok(DEFAULT_PROFILE_NAME.to_owned())
}

/// Resolve the absolute path to a profile directory (does not create it).
pub fn resolve_profile_dir(name: Option<&str>) -> Result<PathBuf, ProfileError> {
    let profile_name = resolve_profile_name(name)?;
    let base = resolve_base_dir()?;
    Ok(base.join(&profile_name))
}

/// Load and validate metadata from a profile directory.
pub fn load_profile(profile_dir: impl AsRef<Path>) -> Result<DiscoveredProfile, ProfileError> {
    let dir = profile_dir.as_ref();
    if !dir.is_dir() {
        return Err(ProfileError::ProfileDirMissing(dir.to_path_buf()));
    }

    let metadata_path = dir.join(METADATA_FILE_NAME);
    let metadata = load_metadata(&metadata_path)?;
    Ok(DiscoveredProfile {
        name: metadata.profile_name.clone(),
        path: dir.to_path_buf(),
        metadata,
    })
}

/// Discover profiles whose login expectations match the provided origin (and optional username).
pub fn discover_profiles(
    origin: &Url,
    username: Option<&str>,
) -> Result<Vec<DiscoveredProfile>, ProfileError> {
    let base_dir = resolve_base_dir()?;
    let mut matches = Vec::new();

    if !base_dir.exists() {
        // Nothing to discover yet; return empty set rather than error.
        return Ok(matches);
    }

    for entry in fs::read_dir(&base_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }

        let profile_dir = entry.path();
        let metadata_path = profile_dir.join(METADATA_FILE_NAME);
        match load_metadata(&metadata_path) {
            Ok(metadata) => {
                if metadata.matches_login(origin, username) {
                    matches.push(DiscoveredProfile {
                        name: metadata.profile_name.clone(),
                        path: profile_dir.clone(),
                        metadata,
                    });
                }
            }
            Err(err) => {
                // Invalid metadata should not prevent discovery of other profiles.
                warn!("Skipping profile at {}: {}", profile_dir.display(), err);
            }
        }
    }

    Ok(matches)
}

/// Conservative Linux default fingerprint used by the v1 -> v2 migration
/// when the source v1 file has no fingerprint. Chosen to be a plausible
/// boring desktop browser; callers are expected to override these values
/// when they have better information (e.g. by inspecting the launched
/// Chromium profile).
pub fn synthesize_default_fingerprint() -> Fingerprint {
    Fingerprint {
        user_agent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                     Chrome/124.0.0.0 Safari/537.36"
            .to_string(),
        viewport: Viewport {
            width: 1280,
            height: 800,
        },
        device_scale_factor: 1.0,
        locale: "en-US".to_string(),
        timezone: "UTC".to_string(),
        accept_language: "en-US,en;q=0.9".to_string(),
        platform: "Linux x86_64".to_string(),
    }
}

fn load_metadata(path: impl AsRef<Path>) -> Result<ProfileMetadata, ProfileError> {
    let path = path.as_ref();
    if !path.exists() {
        return Err(ProfileError::MetadataMissing(path.to_path_buf()));
    }

    let mut file = fs::File::open(path).map_err(|source| ProfileError::MetadataIo {
        path: path.to_path_buf(),
        source,
    })?;

    let mut contents = String::new();
    file.read_to_string(&mut contents).map_err(|source| ProfileError::MetadataIo {
        path: path.to_path_buf(),
        source,
    })?;

    let metadata: ProfileMetadata =
        serde_json::from_str(&contents).map_err(|source| ProfileError::MetadataParse {
            path: path.to_path_buf(),
            source,
        })?;

    metadata.validate(path)?;
    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use tempfile::TempDir;

    /// Serialises every test that reads or changes process environment
    /// variables. The environment is shared by all of the parallel test
    /// runner's threads, and `env::set_var` is not safe to call while another
    /// thread reads it (<https://doc.rust-lang.org/std/env/fn.set_var.html>,
    /// "Safety"); without this lock one test's [`EnvGuard`] overwrote or
    /// restored another test's `ENV_BASE_DIR`/`HOME` while that test ran
    /// (issues/2026-11-03-agent-browser-profiles-tests-race-on-process-environment-variables.org).
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Sets environment variables for the duration of a test and restores them
    /// on drop. Every test that reads the variables the crate consults
    /// (`ENV_BASE_DIR`, `ENV_DEFAULT_PROFILE`, `HOME`, `XDG_DATA_HOME`) must
    /// hold one, even with an empty list, so that it runs under [`ENV_LOCK`].
    struct EnvGuard {
        previous: Vec<(String, Option<String>)>,
        // Declared last and only released when the fields are dropped, which
        // Rust does after `Drop::drop` has restored `previous`: the next holder
        // never sees this guard's values.
        _lock: MutexGuard<'static, ()>,
    }

    impl EnvGuard {
        fn set(vars: &[(&str, Option<&str>)]) -> Self {
            // Lock before reading any variable, so `previous` records values no
            // other guard is about to restore. A test that panicked while
            // holding the lock poisons it, but its guard still restored the
            // environment while unwinding, so the data is sound: keep going.
            let lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let mut previous = Vec::with_capacity(vars.len());
            for (key, value) in vars {
                previous.push((key.to_string(), env::var(key).ok()));
                match value {
                    Some(val) => env::set_var(key, val),
                    None => env::remove_var(key),
                }
            }
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.previous.drain(..) {
                match value {
                    Some(v) => env::set_var(&key, v),
                    None => env::remove_var(&key),
                }
            }
        }
    }

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path = env::temp_dir().join(format!(
            "agent-browser-profiles-{test_name}-{timestamp}.log"
        ));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    /// Regression test for
    /// `issues/2026-11-03-agent-browser-profiles-tests-race-on-process-environment-variables.org`:
    /// while one [`EnvGuard`] is alive, a second one (as another test thread of
    /// the parallel runner would take) must not be able to change or read the
    /// environment, and once the first guard is dropped the second must observe
    /// the variables already restored. Before the fix the second guard got in at
    /// once and recorded the first guard's value as the one to restore.
    #[test]
    fn env_guard_serialises_holders_and_restores_before_release() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _log_path = write_log("env_guard_serialises_holders_and_restores_before_release");
        // A variable no other test touches, so only the two guards below write it.
        const PROBE: &str = "AGENT_BROWSER_PROFILES_TEST_ENV_GUARD_PROBE";
        let first = EnvGuard::set(&[(PROBE, Some("first"))]);

        let (acquired_tx, acquired_rx) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let guard = EnvGuard::set(&[(PROBE, Some("second"))]);
            // `previous` is what the second guard read on entry.
            let seen_on_entry = guard.previous[0].1.clone();
            acquired_tx.send(()).expect("main thread is waiting");
            seen_on_entry
        });

        // With serialisation this always times out: the second guard cannot be
        // acquired while `first` is alive, however long we wait.
        assert!(
            acquired_rx.recv_timeout(Duration::from_millis(250)).is_err(),
            "a second EnvGuard was acquired while the first was still alive"
        );
        assert_eq!(env::var(PROBE).ok().as_deref(), Some("first"));

        drop(first);
        let seen_on_entry = second.join().expect("second guard thread");
        assert_eq!(
            seen_on_entry, None,
            "the second EnvGuard ran before the first restored the environment"
        );
        // Read under a guard too, like every other environment read in here.
        let _check = EnvGuard::set(&[]);
        assert_eq!(env::var_os(PROBE), None, "both guards restored the probe");
    }

    fn sample_metadata(name: &str, origin: &str, username: &str) -> ProfileMetadata {
        ProfileMetadata {
            schema_version: 1,
            profile_name: name.to_string(),
            description: Some("Sample profile".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            created_by: vec!["test-suite".to_string(), "v0".to_string()],
            login_expectations: vec![LoginExpectation {
                origins: vec![origin.to_string()],
                username: Some(username.to_string()),
            }],
            ..ProfileMetadata::default()
        }
    }

    fn write_profile(dir: &Path, metadata: &ProfileMetadata) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(METADATA_FILE_NAME);
        fs::write(&path, serde_json::to_string_pretty(metadata).unwrap()).unwrap();
        path
    }

    /// Verifies that AH_BROWSER_PROFILES_BASE_DIR env var overrides default base dir.
    #[test]
    fn env_override_base_dir_is_used_when_absolute() {
        let _log_path = write_log("env_override_base_dir_is_used_when_absolute");
        let temp = TempDir::new().unwrap();
        let custom = temp.path().join("profiles-root");
        fs::create_dir_all(&custom).unwrap();
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, Some(custom.to_str().unwrap()))]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, custom);
    }

    /// Verifies that relative paths in AH_BROWSER_PROFILES_BASE_DIR are rejected.
    #[test]
    fn relative_env_override_is_rejected() {
        let _log_path = write_log("relative_env_override_is_rejected");
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, Some("relative/path"))]);

        let err = resolve_base_dir().unwrap_err();
        assert!(matches!(err, ProfileError::InvalidBaseDir(_)));
    }

    /// Verifies that Linux defaults to XDG_DATA_HOME for base directory.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_defaults_to_xdg_data_home() {
        let _log_path = write_log("linux_defaults_to_xdg_data_home");
        let temp = TempDir::new().unwrap();
        let xdg = temp.path().join("xdg-data");
        fs::create_dir_all(&xdg).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, None),
            ("XDG_DATA_HOME", Some(xdg.to_str().unwrap())),
            ("HOME", Some(temp.path().to_str().unwrap())),
        ]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, xdg.join("agent-browser-profiles"));
    }

    /// Verifies that macOS defaults to ~/Library/Application Support for base directory.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_defaults_to_library_application_support() {
        let _log_path = write_log("macos_defaults_to_library_application_support");
        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, None), ("HOME", Some(home.to_str().unwrap()))]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(
            resolved,
            home.join("Library/Application Support/agent-browser-profiles")
        );
    }

    /// Verifies that Windows defaults to %APPDATA% for base directory.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_defaults_to_appdata() {
        let _log_path = write_log("windows_defaults_to_appdata");
        let temp = TempDir::new().unwrap();
        let appdata = temp.path().join("AppData");
        fs::create_dir_all(&appdata).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, None),
            ("APPDATA", Some(appdata.to_str().unwrap())),
        ]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, appdata.join("agent-browser-profiles"));
    }

    /// Verifies that profile names must be lowercase slugs without spaces.
    #[test]
    fn profile_name_validation_enforces_slug_rules() {
        let _log_path = write_log("profile_name_validation_enforces_slug_rules");
        assert!(validate_profile_name("default").is_ok());
        assert!(validate_profile_name("profile-1").is_ok());
        assert!(validate_profile_name("alice@example.com").is_ok());
        assert!(validate_profile_name("first.last@corp.example.com").is_ok());
        assert!(validate_profile_name("UPPER").is_err());
        assert!(validate_profile_name("has space").is_err());
        assert!(validate_profile_name("a..b").is_err());
    }

    /// The TypeScript code that re-checks profile names must use exactly the
    /// grammar of [`PROFILE_NAME_PATTERN`]: when the Electron host's copy drifts,
    /// `ah chat-history backfill` and `ah ask` reject profiles that `ah
    /// browser-profiles create` accepted.
    #[test]
    fn typescript_profile_name_checks_match_the_rust_grammar() {
        let _log_path = write_log("typescript_profile_name_checks_match_the_rust_grammar");
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let literal = format!("/{PROFILE_NAME_PATTERN}/");
        for relative in [
            "electron-app/src/main/automation-rpc.ts",
            "electron-app/src/main/browser-automation/voice/managed-profile.ts",
            "scripts/agent-browser-profiles.ts",
        ] {
            let source = fs::read_to_string(repo_root.join(relative))
                .unwrap_or_else(|e| panic!("read {relative}: {e}"));
            assert!(
                source.contains(&literal),
                "{relative} must check profile names with {literal}"
            );
            assert!(
                source.contains(".includes('..')"),
                "{relative} must also reject '..' in profile names"
            );
        }
    }

    /// Verifies that AH_DEFAULT_PROFILE env var overrides default profile name.
    #[test]
    fn resolve_profile_name_prefers_env_override() {
        let _log_path = write_log("resolve_profile_name_prefers_env_override");
        let _guard = EnvGuard::set(&[(ENV_DEFAULT_PROFILE, Some("custom-profile"))]);

        let name = resolve_profile_name(None).unwrap();
        assert_eq!(name, "custom-profile");
    }

    /// Verifies that profile directory is base_dir joined with profile name.
    #[test]
    fn resolve_profile_dir_combines_base_and_name() {
        let _log_path = write_log("resolve_profile_dir_combines_base_and_name");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles-root");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[(ENV_BASE_DIR, Some(base.to_str().unwrap()))]);

        let dir = resolve_profile_dir(Some("my-profile")).unwrap();
        assert_eq!(dir, base.join("my-profile"));
    }

    /// Verifies that profile name defaults to DEFAULT_PROFILE_NAME when unset.
    #[test]
    fn resolve_profile_name_defaults_to_reserved() {
        let _log_path = write_log("resolve_profile_name_defaults_to_reserved");
        let _guard = EnvGuard::set(&[(ENV_DEFAULT_PROFILE, None)]);

        let name = resolve_profile_name(None).unwrap();
        assert_eq!(name, DEFAULT_PROFILE_NAME);
    }

    /// Verifies that Linux falls back to ~/.local/share when XDG_DATA_HOME is unset.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_defaults_to_home_when_xdg_missing() {
        let _log_path = write_log("linux_defaults_to_home_when_xdg_missing");
        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, None),
            ("XDG_DATA_HOME", None),
            ("HOME", Some(home.to_str().unwrap())),
        ]);

        let resolved = resolve_base_dir().unwrap();
        assert_eq!(resolved, home.join(".local/share/agent-browser-profiles"));
    }

    /// Verifies that metadata validation rejects invalid origin URLs.
    #[test]
    fn metadata_validation_rejects_bad_origin() {
        let _log_path = write_log("metadata_validation_rejects_bad_origin");
        let meta = sample_metadata("default", "not-a-url", "alice@example.com");
        let path = PathBuf::from("/tmp/invalid/metadata.json");
        let err = meta.validate(&path).unwrap_err();
        match err {
            ProfileError::MetadataInvalid { reason, .. } => {
                assert!(reason.contains("invalid URL"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    /// Verifies that profile discovery filters by origin URL and username.
    #[test]
    fn discovery_matches_profile_by_origin_and_username() {
        let _log_path = write_log("discovery_matches_profile_by_origin_and_username");
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("profiles");
        fs::create_dir_all(&base).unwrap();
        let _guard = EnvGuard::set(&[
            (ENV_BASE_DIR, Some(base.to_str().unwrap())),
            (ENV_DEFAULT_PROFILE, None),
        ]);

        let profile_a_dir = base.join("primary");
        let profile_b_dir = base.join("secondary");

        write_profile(
            &profile_a_dir,
            &sample_metadata("primary", "https://chatgpt.com", "alice@example.com"),
        );
        write_profile(
            &profile_b_dir,
            &sample_metadata("secondary", "https://chatgpt.com", "bob@example.com"),
        );

        let origin = Url::parse("https://chatgpt.com").unwrap();
        let matches = discover_profiles(&origin, Some("alice@example.com")).unwrap();

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "primary");
    }

    /// Verifies that load_profile reads metadata.json and validates content.
    #[test]
    fn load_profile_reads_and_validates_metadata() {
        let _log_path = write_log("load_profile_reads_and_validates_metadata");
        let temp = TempDir::new().unwrap();
        let profile_dir = temp.path().join("default");
        let metadata = sample_metadata("default", "https://chatgpt.com", "alice@example.com");
        write_profile(&profile_dir, &metadata);

        let loaded = load_profile(&profile_dir).unwrap();
        assert_eq!(loaded.name, "default");
        assert_eq!(loaded.metadata.profile_name, "default");
    }

    // ----------------------------------------------------------------------
    // M10: schema v2 + migration tests
    // ----------------------------------------------------------------------

    fn fixture_v1_metadata_json() -> String {
        // A minimal v1 metadata.json shaped like what an older writer would
        // emit (schemaVersion=1, no v2 fields present).
        r#"{
  "schemaVersion": 1,
  "profileName": "legacy-profile",
  "description": "Sample v1 profile",
  "createdAt": "2024-01-02T03:04:05Z",
  "updatedAt": "2024-01-02T03:04:05Z",
  "createdBy": ["legacy-writer", "v0.1.0"],
  "loginExpectations": [
    {
      "origins": ["https://chatgpt.com"],
      "username": "alice@example.com"
    }
  ]
}"#
        .to_string()
    }

    fn v2_sample() -> ProfileMetadata {
        let now: DateTime<Utc> = "2026-06-07T12:00:00Z".parse().unwrap();
        let mut authenticated_origins = BTreeMap::new();
        authenticated_origins.insert(
            "https://mastodon.social".to_string(),
            AuthenticatedOrigin {
                last_authenticated_at: now,
                method: AuthMethod::CookieSession,
                expires_hint: Some(now),
            },
        );
        ProfileMetadata {
            schema_version: CURRENT_SCHEMA_VERSION,
            profile_name: "marketing-bot-mastodon".to_string(),
            description: Some("Sample v2 profile".to_string()),
            created_at: now,
            updated_at: now,
            created_by: vec!["ah-bot-manager".to_string(), "v0.4.0".to_string()],
            login_expectations: vec![LoginExpectation {
                origins: vec!["https://mastodon.social".to_string()],
                username: Some("@acme_growth".to_string()),
            }],
            authenticated_origins,
            platform_bindings: vec![PlatformBinding {
                platform: "mastodon".to_string(),
                instance: Some("mastodon.social".to_string()),
                account_identifier: "@acme_growth".to_string(),
                display_name: Some("Acme Growth".to_string()),
            }],
            fingerprint: Some(Fingerprint {
                user_agent: "Mozilla/5.0 (X11; Linux x86_64) Test/1.0".to_string(),
                viewport: Viewport {
                    width: 1280,
                    height: 800,
                },
                device_scale_factor: 1.0,
                locale: "en-US".to_string(),
                timezone: "Europe/Berlin".to_string(),
                accept_language: "en-US,en;q=0.9".to_string(),
                platform: "Linux x86_64".to_string(),
            }),
            human_cadence_defaults: Some(HumanCadenceDefaults {
                typing: Some(TypingCadenceOpts {
                    preset: Some("thoughtful".to_string()),
                    target_wpm: Some(65.0),
                    jitter: Some(0.25),
                    pause_probability: None,
                    pause_duration_ms: None,
                }),
                mouse: Some(MouseMotionOpts {
                    curve: Some("bezier".to_string()),
                    overshoot_rate: Some(0.05),
                    duration_ms: None,
                    jitter: None,
                }),
            }),
            extra: BTreeMap::new(),
        }
    }

    /// A v1 metadata.json reads successfully and surfaces all v2 fields with default values.
    #[test]
    fn test_read_v1_returns_normalized_v2() {
        let _log_path = write_log("test_read_v1_returns_normalized_v2");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        std::fs::write(&path, fixture_v1_metadata_json()).unwrap();

        let meta = ProfileMetadata::read_from(&path).unwrap();
        // v1 schemaVersion is preserved in memory (writer bumps it on next write).
        assert_eq!(meta.schema_version, 1);
        assert_eq!(meta.profile_name, "legacy-profile");
        // v2 fields default to empty / None.
        assert!(meta.authenticated_origins.is_empty());
        assert!(meta.platform_bindings.is_empty());
        assert!(meta.fingerprint.is_none());
        assert!(meta.human_cadence_defaults.is_none());
        // No unknown fields in fixture, so extra is empty.
        assert!(meta.extra.is_empty());
    }

    /// Constructed v2 metadata round-trips through write_to / read_from with full fidelity.
    #[test]
    fn test_write_v2_round_trips() {
        let _log_path = write_log("test_write_v2_round_trips");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let original = v2_sample();
        original.write_to(&path).unwrap();
        let read_back = ProfileMetadata::read_from(&path).unwrap();
        assert_eq!(read_back, original);
        // Writing the round-tripped value again produces an identical file.
        let path2 = temp.path().join("metadata-2.json");
        read_back.write_to(&path2).unwrap();
        let bytes1 = std::fs::read(&path).unwrap();
        let bytes2 = std::fs::read(&path2).unwrap();
        assert_eq!(bytes1, bytes2, "second write must be byte-identical");
    }

    /// Running the v1 -> v2 migration twice produces the same result.
    #[test]
    fn test_v1_to_v2_migration_idempotent() {
        let _log_path = write_log("test_v1_to_v2_migration_idempotent");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        std::fs::write(&path, fixture_v1_metadata_json()).unwrap();

        let mut meta = ProfileMetadata::read_from(&path).unwrap();
        meta.migrate_v1_to_v2();
        let after_first = meta.clone();
        meta.migrate_v1_to_v2();
        let after_second = meta;
        assert_eq!(after_first, after_second);
        // The migration bumped schema_version to v2.
        assert_eq!(after_first.schema_version, CURRENT_SCHEMA_VERSION);
        // The migration synthesized a default fingerprint.
        assert!(after_first.fingerprint.is_some());
        // authenticated_origins / platform_bindings remain empty per the
        // conservative-defaults policy.
        assert!(after_first.authenticated_origins.is_empty());
        assert!(after_first.platform_bindings.is_empty());
        // human_cadence_defaults remain None.
        assert!(after_first.human_cadence_defaults.is_none());
    }

    /// The migration preserves a fingerprint that is already present.
    #[test]
    fn test_migration_preserves_existing_fingerprint() {
        let _log_path = write_log("test_migration_preserves_existing_fingerprint");
        let mut meta = v2_sample();
        meta.schema_version = 1;
        let before = meta.fingerprint.clone();
        meta.migrate_v1_to_v2();
        assert_eq!(meta.fingerprint, before);
        assert_eq!(meta.schema_version, CURRENT_SCHEMA_VERSION);
    }

    /// A file with schemaVersion=3 and unknown extra fields parses successfully,
    /// and unknown top-level fields are preserved on write.
    #[test]
    fn test_unknown_v3_fields_ignored() {
        let _log_path = write_log("test_unknown_v3_fields_ignored");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let v3_json = r#"{
  "schemaVersion": 3,
  "profileName": "future-profile",
  "createdAt": "2027-01-01T00:00:00Z",
  "updatedAt": "2027-01-01T00:00:00Z",
  "createdBy": ["future-writer"],
  "loginExpectations": [],
  "futureField": { "nested": "ok" },
  "anotherFutureField": 42
}"#;
        std::fs::write(&path, v3_json).unwrap();

        let meta = ProfileMetadata::read_from(&path).unwrap();
        assert_eq!(meta.schema_version, 3);
        assert_eq!(meta.profile_name, "future-profile");
        // Unknown fields are captured in `extra`.
        assert!(meta.extra.contains_key("futureField"));
        assert!(meta.extra.contains_key("anotherFutureField"));

        // Write back and verify unknown fields are preserved.
        let out = temp.path().join("metadata-out.json");
        meta.write_to(&out).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        // Version was already >= 2 so write_to leaves schemaVersion at 3.
        assert_eq!(written["schemaVersion"], 3);
        assert_eq!(written["futureField"]["nested"], "ok");
        assert_eq!(written["anotherFutureField"], 42);
    }

    /// `siteModes` is read from metadata.json, round-trips verbatim, and a
    /// malformed block leaves the profile readable while `site_policy()`
    /// reports it (so `ah browser` can fail closed).
    #[test]
    fn test_site_modes_read_round_trip_and_malformed_block() {
        let _log_path = write_log("test_site_modes_read_round_trip_and_malformed_block");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let json = r#"{
  "schemaVersion": 2,
  "profileName": "acquisition",
  "createdAt": "2026-11-13T00:00:00Z",
  "updatedAt": "2026-11-13T00:00:00Z",
  "createdBy": ["test"],
  "siteModes": {
    "default": "agent",
    "sites": [
      { "site": "Shop.Example", "mode": "read-only" },
      { "site": "auction.example.net", "mode": "operator-only", "note": "terms forbid agents" }
    ]
  }
}"#;
        std::fs::write(&path, json).unwrap();
        let meta = ProfileMetadata::read_from(&path).unwrap();
        let policy = meta.site_policy().unwrap();
        assert_eq!(policy.rules().len(), 2);
        assert_eq!(policy.rules()[0].site.as_str(), "shop.example");
        assert_eq!(policy.rules()[1].mode, SiteMode::OperatorOnly);

        let out = temp.path().join("metadata-out.json");
        meta.write_to(&out).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        // Written verbatim (the operator's spelling and notes), not normalized.
        assert_eq!(written["siteModes"]["sites"][0]["site"], "Shop.Example");
        assert_eq!(
            written["siteModes"]["sites"][1]["note"],
            "terms forbid agents"
        );

        let malformed = json.replace("\"read-only\"", "\"readonly\"");
        std::fs::write(&path, malformed).unwrap();
        let meta = ProfileMetadata::read_from(&path).expect("profile stays readable");
        let err = meta.site_policy().unwrap_err();
        assert!(err.to_string().contains("siteModes.sites[0].mode"), "{err}");

        let v1 = temp.path().join("v1.json");
        std::fs::write(
            &v1,
            r#"{"schemaVersion":1,"profileName":"old","createdAt":"2025-01-01T00:00:00Z","updatedAt":"2025-01-01T00:00:00Z","createdBy":["x"]}"#,
        )
        .unwrap();
        assert!(
            ProfileMetadata::read_from(&v1)
                .unwrap()
                .site_policy()
                .unwrap()
                .is_unrestricted()
        );
    }

    /// An `authenticatedOrigins` entry survives a write/read round trip.
    #[test]
    fn test_authenticated_origins_round_trip() {
        let _log_path = write_log("test_authenticated_origins_round_trip");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let mut meta = v2_sample();
        meta.authenticated_origins.clear();
        let ts: DateTime<Utc> = "2026-06-07T08:23:11Z".parse().unwrap();
        meta.authenticated_origins.insert(
            "https://example.test".to_string(),
            AuthenticatedOrigin {
                last_authenticated_at: ts,
                method: AuthMethod::OauthRefresh,
                expires_hint: None,
            },
        );
        meta.write_to(&path).unwrap();
        let read_back = ProfileMetadata::read_from(&path).unwrap();
        assert_eq!(read_back.authenticated_origins.len(), 1);
        let entry = &read_back.authenticated_origins["https://example.test"];
        assert_eq!(entry.last_authenticated_at, ts);
        assert_eq!(entry.method, AuthMethod::OauthRefresh);
        assert!(entry.expires_hint.is_none());
    }

    /// Two `platformBindings` entries survive a write/read round trip.
    #[test]
    fn test_platform_bindings_round_trip() {
        let _log_path = write_log("test_platform_bindings_round_trip");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let mut meta = v2_sample();
        meta.platform_bindings = vec![
            PlatformBinding {
                platform: "mastodon".to_string(),
                instance: Some("mastodon.social".to_string()),
                account_identifier: "@one".to_string(),
                display_name: None,
            },
            PlatformBinding {
                platform: "bluesky".to_string(),
                instance: None,
                account_identifier: "did:plc:abc123".to_string(),
                display_name: Some("Two".to_string()),
            },
        ];
        meta.write_to(&path).unwrap();
        let read_back = ProfileMetadata::read_from(&path).unwrap();
        assert_eq!(read_back.platform_bindings.len(), 2);
        assert_eq!(read_back.platform_bindings[0].platform, "mastodon");
        assert_eq!(
            read_back.platform_bindings[0].instance.as_deref(),
            Some("mastodon.social")
        );
        assert_eq!(read_back.platform_bindings[1].platform, "bluesky");
        assert!(read_back.platform_bindings[1].instance.is_none());
        assert_eq!(
            read_back.platform_bindings[1].account_identifier,
            "did:plc:abc123"
        );
    }

    /// A `sourceBrowserProfile` block survives a write/read round trip under
    /// its camelCase key, and a malformed block reads as absent.
    #[test]
    fn test_source_browser_profile_round_trip() {
        let _log_path = write_log("test_source_browser_profile_round_trip");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let mut meta = v2_sample();
        assert_eq!(meta.source_browser_profile(), None);
        let source = SourceBrowserProfile {
            browser_id: "Google Chrome".to_string(),
            display_name: "Default".to_string(),
            profile_dir: "/home/alex/.config/google-chrome/Default".to_string(),
            browser_family: Some("chromium".to_string()),
            device: Some("workstation-1".to_string()),
            imported_at: Some(Utc::now()),
        };
        meta.set_source_browser_profile(&source);
        meta.write_to(&path).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["sourceBrowserProfile"]["browserId"], "Google Chrome");
        assert_eq!(
            raw["sourceBrowserProfile"]["profileDir"],
            source.profile_dir
        );
        let read_back = ProfileMetadata::read_from(&path).unwrap();
        assert_eq!(read_back.source_browser_profile(), Some(source));

        meta.extra.insert(
            SOURCE_BROWSER_PROFILE_KEY.to_string(),
            serde_json::json!("garbage"),
        );
        assert_eq!(meta.source_browser_profile(), None);
    }

    /// A `fingerprint` (with viewport) survives a write/read round trip.
    #[test]
    fn test_fingerprint_with_viewport_round_trip() {
        let _log_path = write_log("test_fingerprint_with_viewport_round_trip");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let mut meta = v2_sample();
        meta.fingerprint = Some(Fingerprint {
            user_agent: "Mozilla/5.0 (X11; Linux x86_64) RoundTrip/1.0".to_string(),
            viewport: Viewport {
                width: 1920,
                height: 1080,
            },
            device_scale_factor: 2.0,
            locale: "de-DE".to_string(),
            timezone: "Europe/Berlin".to_string(),
            accept_language: "de-DE,de;q=0.9,en;q=0.8".to_string(),
            platform: "Linux x86_64".to_string(),
        });
        meta.write_to(&path).unwrap();
        let read_back = ProfileMetadata::read_from(&path).unwrap();
        let fp = read_back.fingerprint.expect("fingerprint preserved");
        assert_eq!(fp.viewport.width, 1920);
        assert_eq!(fp.viewport.height, 1080);
        assert!((fp.device_scale_factor - 2.0).abs() < f32::EPSILON);
        assert_eq!(fp.locale, "de-DE");
        assert_eq!(fp.timezone, "Europe/Berlin");
        assert_eq!(fp.platform, "Linux x86_64");
    }

    /// `humanCadenceDefaults` with only the typing field round-trips correctly.
    #[test]
    fn test_human_cadence_defaults_typing_only() {
        let _log_path = write_log("test_human_cadence_defaults_typing_only");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        let mut meta = v2_sample();
        meta.human_cadence_defaults = Some(HumanCadenceDefaults {
            typing: Some(TypingCadenceOpts {
                preset: Some("texting".to_string()),
                target_wpm: Some(40.0),
                jitter: Some(0.4),
                pause_probability: Some(0.1),
                pause_duration_ms: Some(800.0),
            }),
            mouse: None,
        });
        meta.write_to(&path).unwrap();
        let read_back = ProfileMetadata::read_from(&path).unwrap();
        let hc = read_back.human_cadence_defaults.clone().expect("preserved");
        let typing = hc.typing.expect("typing preserved");
        assert_eq!(typing.preset.as_deref(), Some("texting"));
        assert_eq!(typing.target_wpm, Some(40.0));
        assert_eq!(typing.jitter, Some(0.4));
        assert_eq!(typing.pause_probability, Some(0.1));
        assert_eq!(typing.pause_duration_ms, Some(800.0));
        assert!(hc.mouse.is_none());

        // Round-tripping again must be idempotent at the file level.
        let path2 = temp.path().join("metadata-2.json");
        read_back.write_to(&path2).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            std::fs::read(&path2).unwrap()
        );
    }

    /// A v1 file read, migrated, and written produces a v2 file on disk.
    #[test]
    fn test_v1_file_migrated_and_written_is_v2_on_disk() {
        let _log_path = write_log("test_v1_file_migrated_and_written_is_v2_on_disk");
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("metadata.json");
        std::fs::write(&path, fixture_v1_metadata_json()).unwrap();
        let mut meta = ProfileMetadata::read_from(&path).unwrap();
        assert_eq!(meta.schema_version, 1);
        meta.migrate_v1_to_v2();
        meta.write_to(&path).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json["schemaVersion"], 2);
        assert!(json.get("fingerprint").is_some());
    }
}
