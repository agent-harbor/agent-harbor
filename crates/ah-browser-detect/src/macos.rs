// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::{
    BrowserFamily, BrowserId, BrowserProfileSurvey, BrowserSurvey, BrowserSurveyEntry,
    CookieStoreScheme, DetectError, ImportBlocker, ImportCapability,
};
use ah_process_output::ReliableOutput;
use glob::glob;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub trait DefaultBrowserProbe: Send + Sync {
    fn default_bundle_id(&self, home_dir: &Path) -> Option<String>;
}

#[derive(Debug, Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct SystemDefaultBrowserProbe;

impl DefaultBrowserProbe for SystemDefaultBrowserProbe {
    fn default_bundle_id(&self, home_dir: &Path) -> Option<String> {
        let plist_path = home_dir.join(
            "Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist",
        );
        if !plist_path.exists() {
            return None;
        }

        let output = Command::new("/usr/bin/plutil")
            .env_clear()
            .args(["-convert", "json", "-o", "-"])
            .arg(&plist_path)
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }

        let json: Value = serde_json::from_slice(&output.stdout).ok()?;
        let handlers = json.get("LSHandlers")?.as_array()?;
        for scheme in ["https", "http"] {
            for handler in handlers {
                if handler.get("LSHandlerURLScheme").and_then(Value::as_str) != Some(scheme) {
                    continue;
                }
                if let Some(bundle_id) = handler.get("LSHandlerRoleAll").and_then(Value::as_str) {
                    return Some(bundle_id.to_string());
                }
            }
        }
        None
    }
}

#[derive(Debug, Default)]
pub struct StaticDefaultBrowserProbe {
    bundle_id: Option<String>,
}

impl StaticDefaultBrowserProbe {
    pub fn with_default_browser(mut self, bundle_id: &str) -> Self {
        self.bundle_id = Some(bundle_id.to_string());
        self
    }
}

impl DefaultBrowserProbe for StaticDefaultBrowserProbe {
    fn default_bundle_id(&self, _home_dir: &Path) -> Option<String> {
        self.bundle_id.clone()
    }
}

pub struct MacosDetectionContext<'a> {
    home_dir: PathBuf,
    applications_roots: Vec<PathBuf>,
    default_browser_probe: &'a dyn DefaultBrowserProbe,
}

impl<'a> MacosDetectionContext<'a> {
    pub fn from_process_env(default_browser_probe: &'a dyn DefaultBrowserProbe) -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self {
            applications_roots: vec![
                PathBuf::from("/Applications"),
                home_dir.join("Applications"),
            ],
            home_dir,
            default_browser_probe,
        }
    }

    pub fn for_test(
        home_dir: PathBuf,
        applications_roots: Vec<PathBuf>,
        default_browser_probe: &'a dyn DefaultBrowserProbe,
    ) -> Self {
        Self {
            home_dir,
            applications_roots,
            default_browser_probe,
        }
    }
}

struct BrowserSpec {
    id: BrowserId,
    family: BrowserFamily,
    display_name: &'static str,
    bundle_id: &'static str,
    bundle_binary_relpath: &'static str,
    profile_patterns: &'static [&'static str],
    channels: &'static [&'static str],
}

const BROWSER_SPECS: &[BrowserSpec] = &[
    BrowserSpec {
        id: BrowserId::Chrome,
        family: BrowserFamily::Chromium,
        display_name: "Google Chrome",
        bundle_id: "com.google.Chrome",
        bundle_binary_relpath: "Google Chrome.app/Contents/MacOS/Google Chrome",
        profile_patterns: &[
            "~/Library/Application Support/Google/Chrome{channel}/Default/Cookies",
            "~/Library/Application Support/Google/Chrome{channel}/Profile */Cookies",
        ],
        channels: &["", "-beta", "-dev", "-nightly"],
    },
    BrowserSpec {
        id: BrowserId::Chromium,
        family: BrowserFamily::Chromium,
        display_name: "Chromium",
        bundle_id: "org.chromium.Chromium",
        bundle_binary_relpath: "Chromium.app/Contents/MacOS/Chromium",
        profile_patterns: &[
            "~/Library/Application Support/Chromium/Default/Cookies",
            "~/Library/Application Support/Chromium/Profile */Cookies",
        ],
        channels: &[""],
    },
    BrowserSpec {
        id: BrowserId::Edge,
        family: BrowserFamily::Chromium,
        display_name: "Microsoft Edge",
        bundle_id: "com.microsoft.edgemac",
        bundle_binary_relpath: "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        profile_patterns: &[
            "~/Library/Application Support/Microsoft Edge{channel}/Default/Cookies",
            "~/Library/Application Support/Microsoft Edge{channel}/Profile */Cookies",
        ],
        channels: &["", " Beta", " Dev", " Canary"],
    },
    BrowserSpec {
        id: BrowserId::Brave,
        family: BrowserFamily::Chromium,
        display_name: "Brave",
        bundle_id: "com.brave.Browser",
        bundle_binary_relpath: "Brave Browser.app/Contents/MacOS/Brave Browser",
        profile_patterns: &[
            "~/Library/Application Support/BraveSoftware/Brave-Browser{channel}/Default/Cookies",
            "~/Library/Application Support/BraveSoftware/Brave-Browser{channel}/Profile */Cookies",
        ],
        channels: &["", "-beta", "-dev", "-nightly"],
    },
    BrowserSpec {
        id: BrowserId::Firefox,
        family: BrowserFamily::Firefox,
        display_name: "Firefox",
        bundle_id: "org.mozilla.firefox",
        bundle_binary_relpath: "Firefox.app/Contents/MacOS/firefox",
        profile_patterns: &["~/Library/Application Support/Firefox"],
        channels: &[""],
    },
    BrowserSpec {
        id: BrowserId::Safari,
        family: BrowserFamily::Safari,
        display_name: "Safari",
        bundle_id: "com.apple.Safari",
        bundle_binary_relpath: "Safari.app/Contents/MacOS/Safari",
        profile_patterns: &[
            "~/Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies",
            "~/Library/Cookies/Cookies.binarycookies",
        ],
        channels: &[""],
    },
];

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn survey() -> Result<BrowserSurvey, DetectError> {
    let probe = SystemDefaultBrowserProbe;
    let ctx = MacosDetectionContext::from_process_env(&probe);
    survey_with_context(&ctx)
}

pub fn survey_with_context(ctx: &MacosDetectionContext<'_>) -> Result<BrowserSurvey, DetectError> {
    let default_bundle_id = ctx.default_browser_probe.default_bundle_id(&ctx.home_dir);
    let mut browsers = Vec::new();

    for spec in BROWSER_SPECS {
        let Some(binary_path) = resolve_binary(spec, ctx) else {
            continue;
        };
        let version = match detect_version(&binary_path) {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(
                    browser = ?spec.id,
                    binary_path = %binary_path.display(),
                    %error,
                    "skipping browser with unreadable version output"
                );
                continue;
            }
        };
        let profiles = match spec.family {
            BrowserFamily::Chromium => discover_chromium_profiles(spec, ctx),
            BrowserFamily::Firefox => discover_firefox_profiles(ctx),
            BrowserFamily::Safari => discover_safari_profiles(spec, ctx),
        };
        let profiles = match profiles {
            Ok(profiles) => profiles,
            Err(error) => {
                tracing::warn!(
                    browser = ?spec.id,
                    binary_path = %binary_path.display(),
                    %error,
                    "skipping browser whose profile discovery failed"
                );
                continue;
            }
        };
        if profiles.is_empty() {
            continue;
        }

        browsers.push(BrowserSurveyEntry {
            id: spec.id,
            family: spec.family,
            display_name: spec.display_name.to_string(),
            binary_path,
            version,
            is_default: default_bundle_id.as_deref() == Some(spec.bundle_id),
            profiles,
        });
    }

    Ok(BrowserSurvey { browsers })
}

fn resolve_binary(spec: &BrowserSpec, ctx: &MacosDetectionContext<'_>) -> Option<PathBuf> {
    for root in &ctx.applications_roots {
        let candidate = root.join(spec.bundle_binary_relpath);
        if !candidate.exists() {
            continue;
        }
        let canonical = match fs::canonicalize(&candidate) {
            Ok(canonical) => canonical,
            Err(error) => {
                tracing::warn!(
                    browser = ?spec.id,
                    binary_path = %candidate.display(),
                    %error,
                    "skipping browser binary whose path could not be canonicalized"
                );
                continue;
            }
        };
        if canonical.starts_with(&ctx.home_dir) {
            tracing::warn!(
                browser = ?spec.id,
                binary_path = %canonical.display(),
                "skipping browser binary located under HOME"
            );
            continue;
        }
        return Some(canonical);
    }
    None
}

#[cfg(target_os = "macos")]
fn detect_version(binary_path: &Path) -> Result<String, DetectError> {
    let plist_path = bundle_info_plist(binary_path)?;
    let metadata = fs::symlink_metadata(&plist_path).map_err(DetectError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DetectError::Config(format!(
            "bundle metadata must be a regular file for {}",
            binary_path.display()
        )));
    }

    probe_plist_version_with_plutil(&plist_path)
}

#[cfg(not(target_os = "macos"))]
fn detect_version(binary_path: &Path) -> Result<String, DetectError> {
    let mut probe = Command::new(binary_path);
    probe.env_clear().arg("--version");
    let output = crate::probe_version_output(probe)?;
    if !output.status.success() {
        return Err(DetectError::Config(format!(
            "version command failed for {} with status {}",
            binary_path.display(),
            output.status
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let raw = if stdout.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let version = raw.lines().next().unwrap_or_default().trim();
    if version.is_empty() {
        return Err(DetectError::Config(format!(
            "version command produced no output for {}",
            binary_path.display()
        )));
    }
    Ok(version.to_string())
}

#[cfg(target_os = "macos")]
fn probe_plist_version_with_plutil(plist_path: &Path) -> Result<String, DetectError> {
    use ah_process_output::ReliableOutput;
    let output = Command::new("/usr/bin/plutil")
        .env_clear()
        .args(["-convert", "json", "-o", "-"])
        .arg(plist_path)
        .reliable_output()
        .map_err(DetectError::Io)?;
    if !output.status.success() {
        return Err(DetectError::Config(format!(
            "bundle metadata probe failed for {} with status {}",
            plist_path.display(),
            output.status
        )));
    }

    let json: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        DetectError::Config(format!(
            "bundle metadata probe returned invalid JSON for {}: {error}",
            plist_path.display()
        ))
    })?;
    version_from_plist_json(&json).ok_or_else(|| {
        DetectError::Config(format!(
            "bundle metadata did not expose a version for {}",
            plist_path.display()
        ))
    })
}

#[cfg(target_os = "macos")]
fn version_from_plist_json(json: &Value) -> Option<String> {
    json.get("CFBundleShortVersionString")
        .and_then(Value::as_str)
        .or_else(|| json.get("CFBundleVersion").and_then(Value::as_str))
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(target_os = "macos")]
fn bundle_info_plist(binary_path: &Path) -> Result<PathBuf, DetectError> {
    let contents_dir = binary_path.parent().and_then(Path::parent).ok_or_else(|| {
        DetectError::Config(format!("invalid app bundle path {}", binary_path.display()))
    })?;
    Ok(contents_dir.join("Info.plist"))
}

fn discover_chromium_profiles(
    spec: &BrowserSpec,
    ctx: &MacosDetectionContext<'_>,
) -> Result<Vec<BrowserProfileSurvey>, DetectError> {
    let mut profiles = std::collections::BTreeMap::<PathBuf, BrowserProfileSurvey>::new();

    for rookie_cookie_path in
        expand_browser_paths(spec.profile_patterns, spec.channels, &ctx.home_dir)?
    {
        for cookie_path in chromium_cookie_candidates(&rookie_cookie_path) {
            let Some(profile_dir) = chromium_profile_dir_from_cookie_path(&cookie_path) else {
                continue;
            };
            if !profile_dir.exists() || !cookie_path.exists() {
                continue;
            }
            let profile_name = profile_dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Default")
                .to_string();
            profiles.entry(profile_dir.clone()).or_insert(BrowserProfileSurvey {
                profile_name,
                profile_dir,
                cookie_store_path: cookie_path,
                oscrypt: CookieStoreScheme::ChromiumMacosKeychain,
                import_capability: ImportCapability {
                    can_import: true,
                    blocked_by: None,
                },
            });
        }
    }

    Ok(profiles.into_values().collect())
}

fn discover_firefox_profiles(
    ctx: &MacosDetectionContext<'_>,
) -> Result<Vec<BrowserProfileSurvey>, DetectError> {
    let mut profiles = std::collections::BTreeMap::<PathBuf, BrowserProfileSurvey>::new();
    let mut candidate_roots = std::collections::BTreeSet::<PathBuf>::new();

    for rookie_path in expand_browser_paths(spec_patterns_firefox(), &[""], &ctx.home_dir)? {
        candidate_roots.insert(rookie_path);
    }

    for root in candidate_roots {
        let ini_path = root.join("profiles.ini");
        if !ini_path.exists() {
            continue;
        }
        for (profile_name, profile_dir) in parse_firefox_profiles(&root, &ini_path)? {
            let cookie_store_path = profile_dir.join("cookies.sqlite");
            if !cookie_store_path.exists() {
                continue;
            }
            profiles.entry(profile_dir.clone()).or_insert_with(|| BrowserProfileSurvey {
                profile_name: profile_name.clone(),
                profile_dir: profile_dir.clone(),
                cookie_store_path,
                oscrypt: CookieStoreScheme::FirefoxSqlitePlaintext,
                import_capability: ImportCapability {
                    can_import: true,
                    blocked_by: None,
                },
            });
        }
    }

    Ok(profiles.into_values().collect())
}

fn discover_safari_profiles(
    spec: &BrowserSpec,
    ctx: &MacosDetectionContext<'_>,
) -> Result<Vec<BrowserProfileSurvey>, DetectError> {
    let mut profiles = std::collections::BTreeMap::<PathBuf, BrowserProfileSurvey>::new();

    for cookie_store_path in
        expand_browser_paths(spec.profile_patterns, spec.channels, &ctx.home_dir)?
    {
        if !cookie_store_path.exists() {
            continue;
        }
        let accessible = fs::File::open(&cookie_store_path).is_ok();
        profiles
            .entry(cookie_store_path.clone())
            .or_insert_with(|| BrowserProfileSurvey {
                profile_name: "Default".to_string(),
                profile_dir: cookie_store_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| ctx.home_dir.clone()),
                cookie_store_path,
                oscrypt: CookieStoreScheme::SafariBinaryCookies,
                import_capability: ImportCapability {
                    can_import: accessible,
                    blocked_by: if accessible {
                        None
                    } else {
                        Some(ImportBlocker::FullDiskAccessRequired)
                    },
                },
            });
    }

    Ok(profiles.into_values().collect())
}

fn expand_browser_paths(
    patterns: &[&str],
    channels: &[&str],
    home_dir: &Path,
) -> Result<Vec<PathBuf>, DetectError> {
    let mut paths = Vec::new();
    for pattern in patterns {
        for channel in channels {
            let expanded = pattern
                .replace("{channel}", channel)
                .replace('~', &home_dir.to_string_lossy())
                .replace("$HOME", &home_dir.to_string_lossy());
            let mut variants = vec![expanded.clone()];
            if let Some(prefix) = expanded.strip_suffix("/Cookies") {
                variants.push(format!("{prefix}/Network/Cookies"));
            }
            for variant in variants {
                for entry in
                    glob(&variant).map_err(|err| DetectError::Config(err.msg.to_string()))?
                {
                    let entry = entry.map_err(|err| DetectError::Config(err.to_string()))?;
                    paths.push(entry);
                }
            }
        }
    }
    Ok(paths)
}

fn spec_patterns_firefox() -> &'static [&'static str] {
    &["~/Library/Application Support/Firefox"]
}

fn chromium_cookie_candidates(rookie_cookie_path: &Path) -> Vec<PathBuf> {
    if rookie_cookie_path.file_name().and_then(|name| name.to_str()) == Some("Cookies") {
        if let Some(parent) = rookie_cookie_path.parent() {
            let network_cookie_path = parent.join("Network").join("Cookies");
            if network_cookie_path.exists() {
                return vec![network_cookie_path, rookie_cookie_path.to_path_buf()];
            }
        }
    }
    vec![rookie_cookie_path.to_path_buf()]
}

fn chromium_profile_dir_from_cookie_path(cookie_path: &Path) -> Option<PathBuf> {
    let parent = cookie_path.parent()?;
    if parent.file_name().and_then(|name| name.to_str()) == Some("Network") {
        parent.parent().map(Path::to_path_buf)
    } else {
        Some(parent.to_path_buf())
    }
}

fn parse_firefox_profiles(
    firefox_root: &Path,
    ini_path: &Path,
) -> Result<Vec<(String, PathBuf)>, DetectError> {
    let content = fs::read_to_string(ini_path)?;
    let mut current_name: Option<String> = None;
    let mut current_path: Option<String> = None;
    let mut current_relative = true;
    let mut profiles = Vec::new();

    let flush = |name: &mut Option<String>,
                 path: &mut Option<String>,
                 relative: bool,
                 profiles: &mut Vec<(String, PathBuf)>| {
        if let (Some(profile_name), Some(profile_path)) = (name.take(), path.take()) {
            let Some(candidate) =
                resolve_firefox_profile_path(firefox_root, &profile_path, relative)
            else {
                return;
            };
            profiles.push((profile_name, candidate));
        }
    };

    for line in content.lines().map(str::trim) {
        if line.starts_with('[') {
            flush(
                &mut current_name,
                &mut current_path,
                current_relative,
                &mut profiles,
            );
            current_relative = true;
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "Name" => current_name = Some(value.trim().to_string()),
                "Path" => current_path = Some(value.trim().to_string()),
                "IsRelative" => current_relative = value.trim() == "1",
                _ => {}
            }
        }
    }

    flush(
        &mut current_name,
        &mut current_path,
        current_relative,
        &mut profiles,
    );
    Ok(profiles)
}

fn resolve_firefox_profile_path(
    firefox_root: &Path,
    profile_path: &str,
    relative: bool,
) -> Option<PathBuf> {
    let lexical_root = normalize_path(firefox_root);
    let lexical_candidate = if relative {
        normalize_path(&lexical_root.join(profile_path))
    } else {
        normalize_path(Path::new(profile_path))
    };

    if !lexical_candidate.starts_with(&lexical_root) {
        return None;
    }

    let canonical_root = fs::canonicalize(&lexical_root).ok();
    let canonical_candidate = fs::canonicalize(&lexical_candidate).ok();

    match (canonical_root, canonical_candidate) {
        (Some(root), Some(candidate)) if candidate.starts_with(&root) => Some(candidate),
        (Some(_), Some(_)) => None,
        _ => Some(lexical_candidate),
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}
