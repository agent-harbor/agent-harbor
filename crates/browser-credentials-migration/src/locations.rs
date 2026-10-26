// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where personal browsers keep their user-data directories.
//!
//! Browser discovery ([`crate::discover_browsers_in`]) resolves every
//! browser's directory from a [`BrowserLocations`] value instead of reading
//! the process environment directly. That keeps discovery a pure function of
//! its inputs: production builds the value from `HOME` / `XDG_CONFIG_HOME` /
//! `LOCALAPPDATA` / `APPDATA` ([`BrowserLocations::from_process_env`]), while
//! tests and `ah credentials scan --browser-home <DIR>` build it from one
//! directory treated as the user's home ([`BrowserLocations::under_home`]),
//! so a fixture tree is scanned and the real browser directories of the
//! machine are never touched.
//!
//! The per-OS conventions are listed in
//! `specs/Credential-Minting-and-Sync.md` § "Browser Scan".

use std::path::{Path, PathBuf};

/// The base directory a browser's user-data path is relative to.
///
/// Each OS-specific browser table names the base explicitly, so the same
/// table entry never silently means different things on different systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseDir {
    /// The user's home directory (`~`), e.g. `~/.mozilla/firefox`.
    Home,
    /// The XDG configuration directory: `$XDG_CONFIG_HOME`, defaulting to
    /// `~/.config` (<https://specifications.freedesktop.org/basedir-spec/latest/>).
    XdgConfig,
    /// macOS `~/Library/Application Support`.
    AppSupport,
    /// Windows `%LOCALAPPDATA%` (`~\AppData\Local`).
    LocalAppData,
    /// Windows `%APPDATA%` (`~\AppData\Roaming`).
    RoamingAppData,
}

/// The resolved base directories that browser user-data paths hang off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLocations {
    home: PathBuf,
    xdg_config: PathBuf,
    local_app_data: PathBuf,
    roaming_app_data: PathBuf,
    /// `true` when built by [`Self::under_home`]: every base is derived from
    /// the one directory and no environment variable was consulted.
    overridden: bool,
}

impl BrowserLocations {
    /// Resolve the locations from the process environment.
    ///
    /// Returns `None` when no home directory can be determined (`HOME`, or
    /// `USERPROFILE` on Windows). Relative values of `XDG_CONFIG_HOME`,
    /// `LOCALAPPDATA` and `APPDATA` are ignored, as the XDG base-directory
    /// specification requires for `XDG_CONFIG_HOME`; the home-derived default
    /// is used instead.
    pub fn from_process_env() -> Option<Self> {
        let home = env_absolute("HOME").or_else(|| env_absolute("USERPROFILE"))?;
        let defaults = Self::under_home(&home);
        Some(Self {
            xdg_config: env_absolute("XDG_CONFIG_HOME").unwrap_or(defaults.xdg_config),
            local_app_data: env_absolute("LOCALAPPDATA").unwrap_or(defaults.local_app_data),
            roaming_app_data: env_absolute("APPDATA").unwrap_or(defaults.roaming_app_data),
            home,
            overridden: false,
        })
    }

    /// Treat `home` as the user's home directory and derive every other base
    /// from it, ignoring the environment entirely.
    pub fn under_home(home: impl AsRef<Path>) -> Self {
        let home = home.as_ref().to_path_buf();
        Self {
            xdg_config: home.join(".config"),
            local_app_data: home.join("AppData").join("Local"),
            roaming_app_data: home.join("AppData").join("Roaming"),
            home,
            overridden: true,
        }
    }

    /// The home directory every other base was derived from (or, from the
    /// environment, the resolved `HOME`).
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Whether these locations come from an explicit home override rather
    /// than the process environment.
    pub fn is_override(&self) -> bool {
        self.overridden
    }

    /// Join `relative` onto the requested base directory.
    pub fn resolve(&self, base: BaseDir, relative: &str) -> PathBuf {
        let root = match base {
            BaseDir::Home => &self.home,
            BaseDir::XdgConfig => &self.xdg_config,
            BaseDir::AppSupport => {
                return self.home.join("Library").join("Application Support").join(relative);
            }
            BaseDir::LocalAppData => &self.local_app_data,
            BaseDir::RoamingAppData => &self.roaming_app_data,
        };
        root.join(relative)
    }
}

/// Read an environment variable as an absolute path; empty or relative
/// values are treated as unset.
fn env_absolute(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name)?;
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_home_derives_every_base_from_the_one_directory() {
        let locations = BrowserLocations::under_home("/fixture/home");
        assert!(locations.is_override());
        assert_eq!(
            locations.resolve(BaseDir::XdgConfig, "google-chrome"),
            Path::new("/fixture/home/.config/google-chrome")
        );
        assert_eq!(
            locations.resolve(BaseDir::AppSupport, "Google/Chrome"),
            Path::new("/fixture/home/Library/Application Support/Google/Chrome")
        );
        assert_eq!(
            locations.resolve(BaseDir::LocalAppData, "Chromium"),
            Path::new("/fixture/home/AppData/Local/Chromium")
        );
        assert_eq!(
            locations.resolve(BaseDir::RoamingAppData, "Mozilla"),
            Path::new("/fixture/home/AppData/Roaming/Mozilla")
        );
        assert_eq!(
            locations.resolve(BaseDir::Home, ".mozilla/firefox"),
            Path::new("/fixture/home/.mozilla/firefox")
        );
    }
}
