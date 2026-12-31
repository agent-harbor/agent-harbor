// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The directories that hold the **agents'** browser profiles, the paths for
//! a sandbox to hide whole: the base directory of the Agent Browser Profiles
//! convention (`specs/Agent-Browsers/Agent-Browser-Profiles.md` § "Base
//! Directory") under every name a launcher or the daemon may resolve it to,
//! and the directory the daemon copies agents' signed-in profiles from.
//!
//! Why: a profile is a browser user data directory signed in to the sites an
//! agent acts on (a provider's chat, a forge, an expense tool), so its cookie
//! store holds live sessions with them. A session drives a profile only
//! through the daemon's browser host, which checks the session's grant of
//! `browser-profile:<name>` at each call
//! (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox",
//! `specs/Sensitive-Data-Sources.md` SDS-REQ4 and SDS-REQ11), so a session
//! has no need to open the files. `ah desktop profile-create` and
//! `profile-login` (`crates/ah-cli/src/use_cmd/desktop/browser_profile.rs`)
//! create and open a profile of the session's own below the same base
//! directory by default; a sandbox that hides the base directory hides those
//! too, and their `--base-dir` can name another directory.
//!
//! The person's own browsers are [`crate::browser_stores`]. This list names
//! directories, not profiles: a profile created after the sandbox started
//! lies inside a directory already listed.
//!
//! The names are restated from the crates that own them, so that this crate
//! keeps no dependency on them: `agent_browser_profiles::ENV_BASE_DIR` and
//! its default base directories (`crates/agent-browser-profiles/src/lib.rs`),
//! and the daemon's source of signed-in profiles
//! (`crates/ah-rest-server/src/credentials_provider.rs`, which falls back to
//! the platform's local data directory). A test holds them equal.

use std::path::PathBuf;

use crate::agent_harbor_state::{EnvLookup, StatePlatform, absolute_var};

/// The variable that moves the base directory of the agents' browser
/// profiles (`agent_browser_profiles::ENV_BASE_DIR`).
pub const AGENT_BROWSER_PROFILES_DIR_ENV: &str = "AGENT_BROWSER_PROFILES_DIR";

/// The variable that names the directory the daemon copies agents'
/// signed-in browser profiles from when it refreshes a hard-credential-backed
/// account.
pub const HARD_CRED_SOURCE_PROFILES_DIR_ENV: &str = "AH_HARD_CRED_SOURCE_PROFILES_DIR";

/// The name of the base directory below the platform's data directory.
pub const AGENT_BROWSER_PROFILES_DIR_NAME: &str = "agent-browser-profiles";

/// The directories of the agents' browser profiles on `platform`, resolved
/// through `env`, without touching the filesystem. Paths that do not exist
/// yet are included.
///
/// - [`AGENT_BROWSER_PROFILES_DIR_ENV`] and
///   [`HARD_CRED_SOURCE_PROFILES_DIR_ENV`] when set to an absolute path. A
///   relative value is not listed: the profiles crate refuses it, and the
///   daemon resolves it against its own working directory, which a launcher
///   does not know;
/// - Linux and the other XDG systems: `$XDG_DATA_HOME/agent-browser-profiles`
///   when that variable is absolute, and `~/.local/share/agent-browser-profiles`
///   always, since a launcher and the daemon may see different values of
///   `XDG_DATA_HOME`;
/// - macOS: `~/Library/Application Support/agent-browser-profiles`;
/// - Windows: `%APPDATA%\agent-browser-profiles` (the profiles crate's
///   default) and `%LOCALAPPDATA%\agent-browser-profiles` (the daemon's).
///
/// The caller decides what it can hide: a directory that is the person's
/// home or an ancestor of it is never hidden whole.
pub fn agent_browser_profile_dirs(platform: StatePlatform, env: EnvLookup<'_>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    for key in [
        AGENT_BROWSER_PROFILES_DIR_ENV,
        HARD_CRED_SOURCE_PROFILES_DIR_ENV,
    ] {
        if let Some(dir) = absolute_var(env, key) {
            push(dir);
        }
    }
    match platform {
        StatePlatform::Linux => {
            if let Some(data) = absolute_var(env, "XDG_DATA_HOME") {
                push(data.join(AGENT_BROWSER_PROFILES_DIR_NAME));
            }
            if let Some(home) = absolute_var(env, "HOME") {
                push(home.join(".local/share").join(AGENT_BROWSER_PROFILES_DIR_NAME));
            }
        }
        StatePlatform::MacOs => {
            if let Some(home) = absolute_var(env, "HOME") {
                let support = home.join("Library/Application Support");
                push(support.join(AGENT_BROWSER_PROFILES_DIR_NAME));
            }
        }
        StatePlatform::Windows => {
            for key in ["APPDATA", "LOCALAPPDATA"] {
                if let Some(base) = absolute_var(env, key) {
                    push(base.join(AGENT_BROWSER_PROFILES_DIR_NAME));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    fn dirs(platform: StatePlatform, pairs: &[(&str, &str)]) -> Vec<PathBuf> {
        agent_browser_profile_dirs(platform, &env_of(pairs))
    }

    #[test]
    fn linux_lists_the_default_base_directory() {
        assert_eq!(
            dirs(StatePlatform::Linux, &[("HOME", "/home/u")]),
            vec![PathBuf::from("/home/u/.local/share/agent-browser-profiles")]
        );
    }

    #[test]
    fn linux_lists_both_the_xdg_and_the_home_default_when_they_differ() {
        assert_eq!(
            dirs(
                StatePlatform::Linux,
                &[("HOME", "/home/u"), ("XDG_DATA_HOME", "/data/u")]
            ),
            vec![
                PathBuf::from("/data/u/agent-browser-profiles"),
                PathBuf::from("/home/u/.local/share/agent-browser-profiles"),
            ]
        );
    }

    #[test]
    fn a_moved_base_and_the_daemons_source_directory_are_listed_first() {
        let listed = dirs(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("AGENT_BROWSER_PROFILES_DIR", "/srv/profiles"),
                ("AH_HARD_CRED_SOURCE_PROFILES_DIR", "/srv/minted"),
            ],
        );
        assert_eq!(
            listed,
            vec![
                PathBuf::from("/srv/profiles"),
                PathBuf::from("/srv/minted"),
                PathBuf::from("/home/u/.local/share/agent-browser-profiles"),
            ]
        );
    }

    #[test]
    fn relative_and_empty_values_are_ignored_and_duplicates_listed_once() {
        let listed = dirs(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("XDG_DATA_HOME", "data"),
                (
                    "AGENT_BROWSER_PROFILES_DIR",
                    "/home/u/.local/share/agent-browser-profiles",
                ),
                ("AH_HARD_CRED_SOURCE_PROFILES_DIR", ""),
            ],
        );
        assert_eq!(
            listed,
            vec![PathBuf::from("/home/u/.local/share/agent-browser-profiles")]
        );
        assert!(dirs(StatePlatform::Linux, &[]).is_empty());
    }

    #[test]
    fn macos_and_windows_list_their_platform_directories() {
        assert_eq!(
            dirs(StatePlatform::MacOs, &[("HOME", "/Users/u")]),
            vec![PathBuf::from(
                "/Users/u/Library/Application Support/agent-browser-profiles"
            )]
        );
        let windows = dirs(
            StatePlatform::Windows,
            &[
                ("APPDATA", r"C:\Users\u\AppData\Roaming"),
                ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
            ],
        );
        assert_eq!(windows.len(), 2);
        assert!(windows.iter().all(|dir| dir.ends_with(AGENT_BROWSER_PROFILES_DIR_NAME)));
    }

    /// The names restated above are the ones their owners use: the profiles
    /// crate's variable and default base directories, and the daemon's
    /// source-directory variable. Read from their sources, so this crate
    /// keeps no dependency on them.
    #[test]
    fn the_restated_names_match_their_owners() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let read = |relative: &str| {
            std::fs::read_to_string(crates.join(relative))
                .unwrap_or_else(|error| panic!("read {relative}: {error}"))
        };
        let name = AGENT_BROWSER_PROFILES_DIR_NAME;
        let profiles = read("agent-browser-profiles/src/lib.rs");
        for expected in [
            format!("pub const ENV_BASE_DIR: &str = \"{AGENT_BROWSER_PROFILES_DIR_ENV}\";"),
            format!(".join(\"{name}\")"),
            format!("home.join(\".local/share/{name}\")"),
            format!("home.join(\"Library/Application Support/{name}\")"),
        ] {
            assert!(
                profiles.contains(&expected),
                "profiles crate lacks {expected}"
            );
        }
        let daemon = read("ah-rest-server/src/credentials_provider.rs");
        for expected in [
            format!("std::env::var_os(\"{HARD_CRED_SOURCE_PROFILES_DIR_ENV}\")"),
            format!("std::env::var_os(\"{AGENT_BROWSER_PROFILES_DIR_ENV}\")"),
            format!("dirs::data_local_dir().map(|d| d.join(\"{name}\"))"),
        ] {
            assert!(daemon.contains(&expected), "daemon lacks {expected}");
        }
    }
}
