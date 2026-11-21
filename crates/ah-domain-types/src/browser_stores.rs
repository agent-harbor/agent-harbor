// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The person's web browser profile directories, as paths the Linux sandbox
//! must hide: each browser's cookie store, saved logins and session state.
//!
//! Normative text: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.2
//! (the hidden browser profile directories) and
//! `specs/Sensitive-Data-Sources.md` § "Session availability: three
//! conditions, all required" (the `sensitive-data` path set). Operator
//! decision of 2026-11-19 ("cookie stores: hide them in the sandbox"),
//! recorded in milestone M6 of
//! `milestones/2026-10-22-Department-SaaS-Connectors.milestones.org`.
//!
//! Why: a browser keeps the cookies of every site the person is signed in to
//! in its profile, Agent Harbor's own WebUI among them. Firefox keeps cookie
//! values in plain text in `cookies.sqlite`; Chromium encrypts them with a
//! key from the desktop keyring, or with a fixed, public key when no keyring
//! is available (its `basic` password store). An agent that can read a
//! profile can therefore replay the signed-in WebUI's `ah_ui_session` cookie
//! (every session's history on the SDS5 data endpoints, connector proposal
//! decisions under operator decision Q) and the person's sessions with every
//! other site. Each profile directory is hidden **whole**, as `~/.ssh` is:
//! the cookie store is not the only secret in it (saved passwords, session
//! storage, OAuth refresh tokens of extensions), and its file names differ
//! between browsers and versions.
//!
//! What stays visible: browser **caches** (`~/.cache/mozilla`,
//! `~/.cache/chromium`, …), which hold no cookies, and the browsers that
//! automation tools download and run on throw-away profiles of their own
//! (Playwright's `~/.cache/ms-playwright`, Puppeteer's `~/.cache/puppeteer`).
//! An agent can still run a browser; it cannot run one on the person's own
//! profile. Agent Harbor's managed browser profiles live in Agent Harbor's
//! own directories and are not affected.
//!
//! Like [`crate::client_stores`], the set is joined onto the launch's
//! directories without touching the filesystem; a directory that does not
//! exist is listed too, so a rule-based backend also hides one created later,
//! while the Linux mount backend skips what does not exist. Every entry is a
//! browser-specific directory name: nothing generic (`~/.config`, `~/.cache`)
//! is hidden.
//!
//! **Linux only.** The operator's decision covers the Linux sandbox; on macOS
//! and Windows this set is empty (the browsers' profiles there are a follow-up
//! that needs its own decision, recorded in the milestone).
//!
//! The locations come from each browser's documented or long-standing default:
//!
//! - Firefox: `~/.mozilla/firefox`
//!   (<https://support.mozilla.org/kb/profiles-where-firefox-stores-user-data>),
//!   and since Firefox 147 `$XDG_CONFIG_HOME/mozilla/firefox` for new
//!   profiles; LibreWolf `~/.librewolf`, Waterfox `~/.waterfox`, Floorp
//!   `~/.floorp`, Zen `~/.zen`, which are Firefox forks keeping the same
//!   layout under their own name;
//! - Chromium and the browsers built on it keep a user data directory
//!   (`Default/Cookies`, `Profile 1/Cookies`, …) under `$XDG_CONFIG_HOME`
//!   (<https://chromium.googlesource.com/chromium/src/+/HEAD/docs/user_data_dir.md#linux>):
//!   `chromium`, `google-chrome` (and `-beta`, `-unstable`, `-canary`,
//!   `-for-testing`), `BraveSoftware`, `microsoft-edge` (and `-beta`,
//!   `-dev`), `vivaldi` (and `-snapshot`), `opera` (and `-beta`,
//!   `-developer`), `yandex-browser`, `thorium`;
//! - GNOME Web (Epiphany) `$XDG_DATA_HOME/epiphany`
//!   (<https://gitlab.gnome.org/GNOME/epiphany>), qutebrowser
//!   `$XDG_DATA_HOME/qutebrowser`
//!   (<https://qutebrowser.org/doc/help/configuring.html>), Konqueror
//!   `$XDG_DATA_HOME/konqueror`, Falkon `$XDG_CONFIG_HOME/falkon`, and Tor
//!   Browser through torbrowser-launcher, `$XDG_DATA_HOME/torbrowser`;
//! - Flatpak applications keep their data under `~/.var/app/<app id>`
//!   (<https://docs.flatpak.org/en/latest/conventions.html>), Snap packages
//!   under `~/snap/<name>` (<https://snapcraft.io/docs/data-locations>);
//!   Ubuntu installs Firefox and Chromium as snaps by default.
//!
//! The same browsers' directories are read, outside every sandbox, by
//! `browser-credentials-migration` (`ah credentials scan --browsers`), whose
//! tables (`specs/Credential-Minting-and-Sync.md` § "Browser Scan") this set
//! covers.

use std::path::PathBuf;

use crate::agent_harbor_state::{EnvLookup, StatePlatform, absolute_var};

/// Browser profile directories under the home directory on Linux, relative
/// to `$HOME`: the Firefox family's dot-directories and every browser's
/// Flatpak and Snap homes.
pub const LINUX_HOME_BROWSER_STORES: &[&str] = &[
    // Firefox and its forks. `~/.mozilla` as a whole: it holds Firefox's
    // `firefox/` profiles and SeaMonkey's, and nothing an agent needs.
    ".mozilla",
    ".librewolf",
    ".waterfox",
    ".floorp",
    ".zen",
    // Flatpak.
    ".var/app/org.mozilla.firefox",
    ".var/app/io.gitlab.librewolf-community",
    ".var/app/net.waterfox.waterfox",
    ".var/app/one.ablaze.floorp",
    ".var/app/app.zen_browser.zen",
    ".var/app/org.chromium.Chromium",
    ".var/app/io.github.ungoogled_software.ungoogled_chromium",
    ".var/app/com.google.Chrome",
    ".var/app/com.google.ChromeDev",
    ".var/app/com.brave.Browser",
    ".var/app/com.microsoft.Edge",
    ".var/app/com.vivaldi.Vivaldi",
    ".var/app/com.opera.Opera",
    ".var/app/org.gnome.Epiphany",
    ".var/app/org.qutebrowser.qutebrowser",
    ".var/app/org.kde.falkon",
    ".var/app/org.torproject.torbrowser-launcher",
    // Snap.
    "snap/firefox",
    "snap/chromium",
    "snap/brave",
    "snap/opera",
    "snap/opera-beta",
    "snap/vivaldi",
];

/// Browser profile directories under the XDG configuration directory on
/// Linux (`$XDG_CONFIG_HOME`, default `~/.config`).
pub const LINUX_CONFIG_BROWSER_STORES: &[&str] = &[
    // Firefox 147 and later, for profiles created with the XDG layout.
    "mozilla",
    "chromium",
    "google-chrome",
    "google-chrome-beta",
    "google-chrome-unstable",
    "google-chrome-canary",
    "google-chrome-for-testing",
    "BraveSoftware",
    "microsoft-edge",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "vivaldi",
    "vivaldi-snapshot",
    "opera",
    "opera-beta",
    "opera-developer",
    "yandex-browser",
    "yandex-browser-beta",
    "thorium",
    "falkon",
];

/// Browser profile directories under the XDG data directory on Linux
/// (`$XDG_DATA_HOME`, default `~/.local/share`).
pub const LINUX_DATA_BROWSER_STORES: &[&str] =
    &["epiphany", "qutebrowser", "konqueror", "torbrowser"];

/// The person's browser profile directories on `platform`, resolved through
/// `env`, without touching the filesystem. Empty on macOS and Windows (see the
/// module documentation).
///
/// On Linux the configuration and data entries are joined onto both the
/// default directories under `HOME` and `XDG_CONFIG_HOME` / `XDG_DATA_HOME`
/// when those are set to another absolute path, because the browsers follow
/// the XDG variables (a relative or empty value is ignored, as the XDG Base
/// Directory specification requires).
pub fn browser_profile_stores(platform: StatePlatform, env: EnvLookup<'_>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push_all = |base: &PathBuf, relative: &[&str]| {
        for rel in relative {
            let path = rel.split('/').fold(base.clone(), |path, part| path.join(part));
            if !out.contains(&path) {
                out.push(path);
            }
        }
    };
    match platform {
        StatePlatform::Linux => {
            let home = absolute_var(env, "HOME");
            if let Some(home) = &home {
                push_all(home, LINUX_HOME_BROWSER_STORES);
                push_all(&home.join(".config"), LINUX_CONFIG_BROWSER_STORES);
                push_all(
                    &home.join(".local").join("share"),
                    LINUX_DATA_BROWSER_STORES,
                );
            }
            if let Some(config) = absolute_var(env, "XDG_CONFIG_HOME") {
                push_all(&config, LINUX_CONFIG_BROWSER_STORES);
            }
            if let Some(data) = absolute_var(env, "XDG_DATA_HOME") {
                push_all(&data, LINUX_DATA_BROWSER_STORES);
            }
        }
        StatePlatform::MacOs | StatePlatform::Windows => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    /// The Linux set holds the profile directory of every browser the
    /// decision names (Firefox with its `cookies.sqlite` profiles, Chromium's
    /// and Chrome's user data directories with `Default/Cookies`) and their
    /// Flatpak and Snap homes, joined onto `HOME`, and holds nothing for an
    /// unset or relative `HOME`.
    #[test]
    fn the_linux_set_names_every_browser_profile_directory() {
        let env = env_of(&[("HOME", "/home/fixture")]);
        let linux = browser_profile_stores(StatePlatform::Linux, &env);
        for expected in [
            "/home/fixture/.mozilla",
            "/home/fixture/.config/mozilla",
            "/home/fixture/.config/chromium",
            "/home/fixture/.config/google-chrome",
            "/home/fixture/.config/BraveSoftware",
            "/home/fixture/.config/microsoft-edge",
            "/home/fixture/.config/vivaldi",
            "/home/fixture/.config/opera",
            "/home/fixture/.librewolf",
            "/home/fixture/.local/share/epiphany",
            "/home/fixture/.local/share/qutebrowser",
            "/home/fixture/snap/firefox",
            "/home/fixture/snap/chromium",
            "/home/fixture/.var/app/org.mozilla.firefox",
            "/home/fixture/.var/app/org.chromium.Chromium",
            "/home/fixture/.var/app/com.google.Chrome",
        ] {
            assert!(linux.contains(&PathBuf::from(expected)), "{expected}");
        }
        assert_eq!(
            linux.len(),
            LINUX_HOME_BROWSER_STORES.len()
                + LINUX_CONFIG_BROWSER_STORES.len()
                + LINUX_DATA_BROWSER_STORES.len()
        );
        for env in [env_of(&[]), env_of(&[("HOME", "relative/home")])] {
            assert!(browser_profile_stores(StatePlatform::Linux, &env).is_empty());
        }
    }

    /// Nothing an agent legitimately needs is hidden: no generic directory,
    /// and no cache. Playwright's and Puppeteer's downloaded browsers (which
    /// run on throw-away profiles) stay reachable, and so do the browsers'
    /// caches; every entry is strictly inside a browser-specific directory.
    #[test]
    fn the_set_hides_no_cache_and_no_generic_directory() {
        let env = env_of(&[("HOME", "/home/fixture")]);
        let linux = browser_profile_stores(StatePlatform::Linux, &env);
        let home = PathBuf::from("/home/fixture");
        let must_stay_visible = [
            home.clone(),
            home.join(".config"),
            home.join(".local"),
            home.join(".local").join("share"),
            home.join(".cache"),
            home.join(".cache").join("ms-playwright"),
            home.join(".cache").join("puppeteer"),
            home.join(".cache").join("mozilla"),
            home.join(".cache").join("chromium"),
            home.join("snap"),
            home.join(".var").join("app"),
        ];
        for path in &linux {
            for visible in &must_stay_visible {
                assert!(
                    !visible.starts_with(path),
                    "{} would hide {}",
                    path.display(),
                    visible.display()
                );
            }
        }
    }

    /// The configuration and data entries follow `XDG_CONFIG_HOME` and
    /// `XDG_DATA_HOME` as the browsers do, in addition to the defaults under
    /// `HOME`; a relative XDG value is ignored.
    #[test]
    fn the_set_follows_the_xdg_directories() {
        let env = env_of(&[
            ("HOME", "/home/fixture"),
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
        ]);
        let linux = browser_profile_stores(StatePlatform::Linux, &env);
        for expected in [
            "/xdg/config/chromium",
            "/xdg/config/google-chrome",
            "/xdg/config/mozilla",
            "/xdg/data/epiphany",
            "/home/fixture/.config/chromium",
            "/home/fixture/.local/share/epiphany",
        ] {
            assert!(linux.contains(&PathBuf::from(expected)), "{expected}");
        }
        let env = env_of(&[("HOME", "/home/fixture"), ("XDG_CONFIG_HOME", "relative")]);
        let linux = browser_profile_stores(StatePlatform::Linux, &env);
        assert!(
            !linux.iter().any(|path| path.starts_with("relative")),
            "{linux:?}"
        );
    }

    /// An odd XDG value never widens the set beyond browser-named
    /// directories: an empty value is ignored like a relative one, and a value
    /// of `/` or of `HOME` itself only adds `<value>/<browser directory>`
    /// entries, never the value, `/`, `HOME` or a generic directory.
    #[test]
    fn an_odd_xdg_value_adds_only_browser_named_directories() {
        let defaults =
            browser_profile_stores(StatePlatform::Linux, &env_of(&[("HOME", "/home/fixture")]));
        let env = env_of(&[
            ("HOME", "/home/fixture"),
            ("XDG_CONFIG_HOME", ""),
            ("XDG_DATA_HOME", ""),
        ]);
        assert_eq!(browser_profile_stores(StatePlatform::Linux, &env), defaults);
        let browser_names: Vec<&str> = LINUX_CONFIG_BROWSER_STORES
            .iter()
            .chain(LINUX_DATA_BROWSER_STORES)
            .copied()
            .collect();
        for odd in ["/", "/home/fixture"] {
            let pairs = [
                ("HOME", "/home/fixture"),
                ("XDG_CONFIG_HOME", odd),
                ("XDG_DATA_HOME", odd),
            ];
            let env = env_of(&pairs);
            let linux = browser_profile_stores(StatePlatform::Linux, &env);
            for path in linux.iter().filter(|path| !defaults.contains(path)) {
                assert_eq!(path.parent(), Some(std::path::Path::new(odd)), "{path:?}");
                let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
                assert!(browser_names.contains(&name), "{path:?}");
            }
            for generic in [
                "/",
                "/home/fixture",
                "/home/fixture/.config",
                "/home/fixture/.cache",
            ] {
                assert!(!linux.contains(&PathBuf::from(generic)), "{odd}: {generic}");
            }
        }
    }

    /// The decision covers the Linux sandbox only.
    #[test]
    fn the_set_is_empty_on_macos_and_windows() {
        let env = env_of(&[
            ("HOME", "/Users/fixture"),
            ("APPDATA", "C:\\Users\\fixture\\AppData\\Roaming"),
            ("LOCALAPPDATA", "C:\\Users\\fixture\\AppData\\Local"),
        ]);
        assert!(browser_profile_stores(StatePlatform::MacOs, &env).is_empty());
        assert!(browser_profile_stores(StatePlatform::Windows, &env).is_empty());
    }
}
