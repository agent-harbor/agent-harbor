// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local stores of the mail and chat clients the history adapters read
//! from, as paths a sandbox must hide (Sensitive Data Sources SDS9).
//!
//! Normative text: `specs/Sensitive-Data-Sources.md` § "Session availability:
//! three conditions, all required" ("All profiles hide a `sensitive-data`
//! path set: … the local stores of the mail and chat clients the adapters
//! use") and § "History adapters as implemented (SDS9)". A history adapter
//! runs in the daemon, outside every sandbox, so an agent never needs these
//! stores: it reads the same conversations through `ah history`, governed,
//! budgeted, masked and audited. Left visible, a client's store would be a
//! second, ungoverned path to the same history (a Slack or Signal desktop
//! client's databases, a Telegram Desktop `tdata` session, Apple Messages'
//! `chat.db`, a Thunderbird profile's mail folders), and several of them hold
//! the client's session tokens as well.
//!
//! The set names each client's whole data directory, for the families the
//! adapters cover (team chat, personal messaging, e-mail) and the clients
//! whose stores are well known; a directory that does not exist is listed
//! too, so a rule-based backend (Seatbelt, the AgentHarborFS classifier)
//! also hides one created after the sandbox started, while the Linux mount
//! backend skips what does not exist. Every entry is a client-specific
//! directory name: nothing generic (`~/mail`) is hidden, since that could be
//! anyone's project directory.
//!
//! The paths come from each client's documented or long-standing default
//! location:
//!
//! - Slack: <https://slack.com/help/articles/360035635174> (the desktop
//!   app's data directory);
//! - Telegram Desktop's `tdata`: <https://github.com/telegramdesktop/tdesktop>
//!   (`Telegram Desktop` under the platform's application-data directory,
//!   `~/.local/share/TelegramDesktop` on Linux);
//! - Signal Desktop: <https://support.signal.org/hc/en-us/articles/360007059752>;
//! - Apple Messages: `~/Library/Messages/chat.db`;
//! - Thunderbird profiles: <https://support.mozilla.org/kb/profiles-where-thunderbird-stores-user-data>;
//! - Evolution: <https://help.gnome.org/users/evolution/stable/data-storage.html>;
//! - Flatpak applications keep their data under `~/.var/app/<app id>`
//!   (<https://docs.flatpak.org/en/latest/conventions.html>).

use std::path::PathBuf;

use crate::agent_harbor_state::{EnvLookup, StatePlatform, absolute_var};

/// Client stores under the home directory on Linux and the other XDG
/// systems, relative to `$HOME`.
pub const LINUX_HOME_CLIENT_STORES: &[&str] = &[
    // Team chat.
    ".config/Slack",
    ".var/app/com.slack.Slack",
    ".config/discord",
    ".config/discordcanary",
    ".config/discordptb",
    ".var/app/com.discordapp.Discord",
    ".config/Element",
    ".var/app/im.riot.Riot",
    ".config/Microsoft/Microsoft Teams",
    ".config/teams-for-linux",
    ".config/Zulip",
    // Personal messaging.
    ".local/share/TelegramDesktop",
    ".var/app/org.telegram.desktop",
    ".config/Signal",
    ".var/app/org.signal.Signal",
    // E-mail.
    ".thunderbird",
    ".mozilla-thunderbird",
    ".var/app/org.mozilla.Thunderbird",
    ".local/share/evolution",
    ".cache/evolution",
    ".var/app/org.gnome.Evolution",
    ".local/share/geary",
    ".var/app/org.gnome.Geary",
    ".local/share/akonadi",
    ".local/share/local-mail",
    "Maildir",
    ".config/Mailspring",
    // Snap packages keep each application's data under `~/snap/<name>`
    // (<https://snapcraft.io/docs/data-locations>); Ubuntu installs
    // Thunderbird as a snap by default, and Slack, Signal, Telegram,
    // Discord and the others are published as snaps too.
    "snap/slack",
    "snap/discord",
    "snap/element-desktop",
    "snap/teams-for-linux",
    "snap/zulip",
    "snap/telegram-desktop",
    "snap/signal-desktop",
    "snap/whatsapp-for-linux",
    "snap/thunderbird",
    "snap/evolution",
    "snap/mailspring",
];

/// Client stores under the home directory on macOS, relative to `$HOME`.
pub const MACOS_HOME_CLIENT_STORES: &[&str] = &[
    // Team chat.
    "Library/Application Support/Slack",
    "Library/Containers/com.tinyspeck.slackmacgap",
    "Library/Application Support/discord",
    "Library/Application Support/Element",
    "Library/Application Support/Microsoft/Teams",
    "Library/Containers/com.microsoft.teams2",
    "Library/Application Support/Zulip",
    // Personal messaging.
    "Library/Messages",
    "Library/Application Support/Telegram Desktop",
    "Library/Group Containers/6N38VWS5BX.ru.keepcoder.Telegram",
    "Library/Application Support/Signal",
    "Library/Group Containers/group.net.whatsapp.WhatsApp.shared",
    "Library/Containers/net.whatsapp.WhatsApp",
    "Library/Containers/desktop.WhatsApp",
    // The Electron WhatsApp Desktop, before the native app.
    "Library/Application Support/WhatsApp",
    // E-mail.
    "Library/Mail",
    "Library/Containers/com.apple.mail",
    "Library/Group Containers/group.com.apple.mail",
    "Library/Thunderbird",
    "Library/Group Containers/UBF8T346G9.Office/Outlook",
    "Library/Application Support/Mailspring",
];

/// Client stores under `%APPDATA%` (the roaming application data) on Windows.
pub const WINDOWS_ROAMING_CLIENT_STORES: &[&str] = &[
    "Slack",
    "discord",
    "Element",
    "Microsoft\\Teams",
    "Zulip",
    "Telegram Desktop",
    "Signal",
    "Thunderbird",
];

/// Client stores under `%LOCALAPPDATA%` on Windows.
pub const WINDOWS_LOCAL_CLIENT_STORES: &[&str] = &[
    "Microsoft\\Outlook",
    "Packages\\5319275A.WhatsAppDesktop_cv1g1gvanyjgm",
    "Packages\\microsoft.windowscommunicationsapps_8wekyb3d8bbwe",
    "Packages\\MSTeams_8wekyb3d8bbwe",
];

/// The local stores of the mail and chat clients on `platform`, resolved
/// through `env`, without touching the filesystem.
pub fn communication_client_stores(platform: StatePlatform, env: EnvLookup<'_>) -> Vec<PathBuf> {
    let join_all = |base: PathBuf, relative: &[&str], separator: char| -> Vec<PathBuf> {
        relative
            .iter()
            .map(|rel| rel.split(separator).fold(base.clone(), |path, part| path.join(part)))
            .collect()
    };
    let mut out = Vec::new();
    match platform {
        StatePlatform::Linux => {
            if let Some(home) = absolute_var(env, "HOME") {
                out.extend(join_all(home, LINUX_HOME_CLIENT_STORES, '/'));
            }
        }
        StatePlatform::MacOs => {
            if let Some(home) = absolute_var(env, "HOME") {
                out.extend(join_all(home, MACOS_HOME_CLIENT_STORES, '/'));
            }
        }
        StatePlatform::Windows => {
            if let Some(roaming) = absolute_var(env, "APPDATA") {
                out.extend(join_all(roaming, WINDOWS_ROAMING_CLIENT_STORES, '\\'));
            }
            if let Some(local) = absolute_var(env, "LOCALAPPDATA") {
                out.extend(join_all(local, WINDOWS_LOCAL_CLIENT_STORES, '\\'));
            }
        }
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

    /// The set holds every family's well-known store on each platform, joined
    /// onto the platform's base directory, and nothing when the base is unset
    /// or relative (an invalid `HOME` must not hide a relative path).
    #[test]
    fn the_client_stores_are_resolved_per_platform() {
        let env = env_of(&[("HOME", "/home/fixture")]);
        let linux = communication_client_stores(StatePlatform::Linux, &env);
        for expected in [
            "/home/fixture/.config/Slack",
            "/home/fixture/.local/share/TelegramDesktop",
            "/home/fixture/.config/Signal",
            "/home/fixture/.thunderbird",
            "/home/fixture/.local/share/evolution",
            "/home/fixture/.var/app/org.signal.Signal",
            // Ubuntu's default Thunderbird, and the chat clients' snaps.
            "/home/fixture/snap/thunderbird",
            "/home/fixture/snap/slack",
            "/home/fixture/snap/signal-desktop",
            "/home/fixture/snap/telegram-desktop",
            "/home/fixture/.config/Mailspring",
        ] {
            assert!(linux.contains(&PathBuf::from(expected)), "{expected}");
        }
        assert_eq!(linux.len(), LINUX_HOME_CLIENT_STORES.len());

        let env = env_of(&[("HOME", "/Users/fixture")]);
        let macos = communication_client_stores(StatePlatform::MacOs, &env);
        for expected in [
            "/Users/fixture/Library/Messages",
            "/Users/fixture/Library/Mail",
            "/Users/fixture/Library/Application Support/Slack",
            "/Users/fixture/Library/Application Support/Signal",
            "/Users/fixture/Library/Application Support/WhatsApp",
            "/Users/fixture/Library/Application Support/Mailspring",
        ] {
            assert!(macos.contains(&PathBuf::from(expected)), "{expected}");
        }

        let env = env_of(&[
            ("APPDATA", "C:\\Users\\fixture\\AppData\\Roaming"),
            ("LOCALAPPDATA", "C:\\Users\\fixture\\AppData\\Local"),
        ]);
        let windows = communication_client_stores(StatePlatform::Windows, &env);
        assert_eq!(
            windows.len(),
            WINDOWS_ROAMING_CLIENT_STORES.len() + WINDOWS_LOCAL_CLIENT_STORES.len()
        );
        assert!(
            windows.iter().any(|path| path.to_string_lossy().ends_with("Signal")),
            "{windows:?}"
        );

        for env in [env_of(&[]), env_of(&[("HOME", "relative/home")])] {
            assert!(communication_client_stores(StatePlatform::Linux, &env).is_empty());
        }
    }
}
