// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-aware on-disk locations for third-party agent state.
//!
//! Several third-party agents do NOT use the XDG layout on Windows, so a
//! home-relative path that is correct on Linux/macOS silently points at a
//! directory the agent never touches on Windows. Every Agent Harbor component
//! that needs such a location (launcher, recorder session watcher, session
//! forker, session writer, supervised-run cleanup) must derive it from the
//! helpers here rather than re-deriving it, so the producer and the consumers
//! can never drift apart.
//!
//! # Goose
//!
//! Goose resolves its config/data directories through the [`etcetera`] crate:
//!
//! ```text
//! // goose 1.28: crates/goose/src/config/paths.rs
//! if let Ok(root) = std::env::var("GOOSE_PATH_ROOT") {
//!     PathBuf::from(root).join("data")
//! } else {
//!     choose_app_strategy(/* Block, Block, goose */)?.data_dir()
//! }
//! // + "sessions/sessions.db"
//! ```
//!
//! `etcetera::choose_app_strategy` selects the `Xdg` strategy on unix and the
//! `Windows` strategy on Windows, and the two disagree about everything:
//!
//! | | data dir | sessions store |
//! |---|---|---|
//! | unix (`Xdg`) | `$XDG_DATA_HOME/goose` (default `~/.local/share/goose`) | `<data>/sessions/sessions.db` |
//! | Windows (`Windows`) | `%APPDATA%\Block\goose\data` | `<data>\sessions\sessions.db` |
//!
//! The `Windows` strategy anchors on the *roaming* `%APPDATA%` (i.e.
//! `<home>\AppData\Roaming`), appends `<author>\<app_name>`, and then a
//! `config` / `data` / `cache` leaf per directory kind — it IGNORES the `XDG_*`
//! variables entirely. That is why redirecting only `XDG_DATA_HOME` at a
//! sandboxed home is a no-op for goose on Windows, and why watching
//! `<home>/.local/share/goose/sessions` there observes nothing.
//!
//! References:
//! - goose path precedence: <https://github.com/block/goose/blob/main/crates/goose/src/config/paths.rs>
//! - goose session store: <https://github.com/block/goose/blob/main/crates/goose/src/session/session_manager.rs>
//! - `etcetera` Windows strategy: <https://docs.rs/etcetera/latest/etcetera/app_strategy/struct.Windows.html>
//! - `etcetera` XDG strategy: <https://docs.rs/etcetera/latest/etcetera/app_strategy/struct.Xdg.html>
//!
//! [`etcetera`]: https://docs.rs/etcetera

use std::path::{Path, PathBuf};

/// Filename of goose's single SQLite session store. Goose only resumes from a
/// file with exactly this name inside [`goose_sessions_dir`].
pub const GOOSE_SESSIONS_DB_FILE: &str = "sessions.db";

/// Goose's highest-precedence path override.
///
/// Goose 1.28 checks this before resolving any platform home/XDG directory.
/// An inherited developer value would therefore defeat an otherwise complete
/// isolated `HOME` setup. Launchers that intend to isolate Goose must remove
/// this variable after applying caller-provided environment overrides.
pub const GOOSE_PATH_ROOT_ENV_VAR: &str = "GOOSE_PATH_ROOT";

/// Private explicit path root used by launch surfaces that cannot portably
/// remove environment variables from a serialized child command.
///
/// Goose maps this root to `<root>/{config,data,state}`. Overriding an inherited
/// `GOOSE_PATH_ROOT` with this launch-local value is equivalent to removing it
/// for isolation purposes, while remaining representable as a cross-platform
/// `KEY=VALUE` child-environment override.
pub fn goose_isolated_path_root(home: &Path) -> PathBuf {
    home.join(".goose-path-root")
}

/// Trailing path fragment identifying goose's data directory on Windows
/// (`%APPDATA%\Block\goose\data`), expressed with `/` separators.
///
/// Exposed for *path classification* (deciding whether an arbitrary path looks
/// like a goose session file), where the `%APPDATA%` prefix is unknown and the
/// platform of the machine that produced the path may not be the current one.
pub const GOOSE_WINDOWS_DATA_DIR_SUFFIX: &str = "Block/goose/data";

/// Trailing path fragment identifying goose's data directory on unix
/// (`~/.local/share/goose`), expressed with `/` separators. See
/// [`GOOSE_WINDOWS_DATA_DIR_SUFFIX`] for why both are exposed.
pub const GOOSE_POSIX_DATA_DIR_SUFFIX: &str = ".local/share/goose";

/// Goose's data directory relative to a home directory, for the current
/// platform.
///
/// * Windows: `AppData/Roaming/Block/goose/data`
/// * unix: `.local/share/goose`
pub fn goose_data_dir_relative() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from("AppData")
            .join("Roaming")
            .join("Block")
            .join("goose")
            .join("data")
    } else {
        PathBuf::from(".local").join("share").join("goose")
    }
}

/// Goose's session-store directory relative to a home directory, for the
/// current platform. See [`goose_data_dir_relative`].
pub fn goose_sessions_dir_relative() -> PathBuf {
    goose_data_dir_relative().join("sessions")
}

/// Goose's log directory relative to a home directory, for the current
/// platform.
///
/// On Windows `etcetera`'s strategy has no state directory, so goose keeps its
/// CLI logs beside the session store under the data dir
/// (`%APPDATA%\Block\goose\data\logs`). On unix they live under
/// `$XDG_STATE_HOME/goose/logs` (default `~/.local/state/goose/logs`).
pub fn goose_logs_dir_relative() -> PathBuf {
    if cfg!(windows) {
        goose_data_dir_relative().join("logs")
    } else {
        PathBuf::from(".local").join("state").join("goose").join("logs")
    }
}

/// Goose's data directory inside `home`.
pub fn goose_data_dir(home: &Path) -> PathBuf {
    home.join(goose_data_dir_relative())
}

/// Goose's session-store directory inside `home` — the directory that holds
/// [`GOOSE_SESSIONS_DB_FILE`] and any legacy per-session `*.jsonl` files.
pub fn goose_sessions_dir(home: &Path) -> PathBuf {
    home.join(goose_sessions_dir_relative())
}

/// Goose's SQLite session store inside `home`.
pub fn goose_sessions_db_path(home: &Path) -> PathBuf {
    goose_sessions_dir(home).join(GOOSE_SESSIONS_DB_FILE)
}

/// Goose's log directory inside `home`.
pub fn goose_logs_dir(home: &Path) -> PathBuf {
    home.join(goose_logs_dir_relative())
}

/// Goose's data directory below an explicit platform data-home root.
///
/// `data_home` is whatever the current platform's `etcetera` strategy anchors
/// on: `$XDG_DATA_HOME` on unix, `%APPDATA%` on Windows. Use this when the
/// child environment publishes that root directly; use [`goose_data_dir`] when
/// only the home directory is known.
pub fn goose_data_dir_under_data_home(data_home: &Path) -> PathBuf {
    if cfg!(windows) {
        data_home.join("Block").join("goose").join("data")
    } else {
        data_home.join("goose")
    }
}

/// Goose's session-store directory below an explicit platform data-home root.
/// See [`goose_data_dir_under_data_home`].
pub fn goose_sessions_dir_under_data_home(data_home: &Path) -> PathBuf {
    goose_data_dir_under_data_home(data_home).join("sessions")
}

/// Goose's session-store directory below an explicit `GOOSE_PATH_ROOT`.
///
/// Unlike a platform data-home, Goose itself appends the `data` directory to
/// this root before appending `sessions`.
pub fn goose_sessions_dir_under_path_root(path_root: &Path) -> PathBuf {
    path_root.join("data").join("sessions")
}

/// Goose's SQLite store below an explicit `GOOSE_PATH_ROOT`.
pub fn goose_sessions_db_path_under_path_root(path_root: &Path) -> PathBuf {
    goose_sessions_dir_under_path_root(path_root).join(GOOSE_SESSIONS_DB_FILE)
}

/// Name of goose's YAML configuration file.
pub const GOOSE_CONFIG_FILE: &str = "config.yaml";

/// Goose's configuration directory below an explicit `GOOSE_PATH_ROOT`.
///
/// Goose appends `config` to the path root, exactly as it appends `data` for the
/// session store. Confirmed against goose 1.41.0 (`goose info` prints
/// `Config dir: <GOOSE_PATH_ROOT>\config`).
pub fn goose_config_dir_under_path_root(path_root: &Path) -> PathBuf {
    path_root.join("config")
}

/// Goose's `config.yaml` below an explicit `GOOSE_PATH_ROOT`.
/// See [`goose_config_dir_under_path_root`].
pub fn goose_config_path_under_path_root(path_root: &Path) -> PathBuf {
    goose_config_dir_under_path_root(path_root).join(GOOSE_CONFIG_FILE)
}

/// Name of the environment variable whose value is goose's platform data-home
/// root: `XDG_DATA_HOME` on unix, `APPDATA` on Windows.
///
/// Goose ignores `XDG_DATA_HOME` on Windows, so consumers that redirect (or
/// read back) goose's store through the environment must use this rather than
/// assuming XDG.
pub fn goose_data_home_env_var() -> &'static str {
    if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_DATA_HOME"
    }
}

/// Environment values that make Goose's platform directory resolution
/// hermetic below `home`.
///
/// The complete set is returned on every platform. That keeps launch code
/// portable and prevents an inherited `XDG_DATA_HOME`, `%APPDATA%`, or
/// `%USERPROFILE%` from winning when the same command is moved between hosts.
/// Callers must also remove [`GOOSE_PATH_ROOT_ENV_VAR`], whose precedence is
/// higher than all of these variables in current Goose.
pub fn goose_isolated_home_env(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("HOME", home.to_path_buf()),
        ("USERPROFILE", home.to_path_buf()),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_DATA_HOME", home.join(".local").join("share")),
        ("XDG_STATE_HOME", home.join(".local").join("state")),
        ("XDG_CACHE_HOME", home.join(".cache")),
        ("APPDATA", home.join("AppData").join("Roaming")),
        ("LOCALAPPDATA", home.join("AppData").join("Local")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Normalize to `/` so one expectation can describe both separators.
    fn norm(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn goose_paths_follow_the_platform_strategy() {
        let home = Path::new("/home/user");
        let sessions = norm(&goose_sessions_dir(home));
        let db = norm(&goose_sessions_db_path(home));

        if cfg!(windows) {
            assert_eq!(
                sessions, "/home/user/AppData/Roaming/Block/goose/data/sessions",
                "Windows goose store must follow etcetera's Windows strategy"
            );
        } else {
            assert_eq!(
                sessions, "/home/user/.local/share/goose/sessions",
                "unix goose store must stay on the XDG layout"
            );
        }
        assert_eq!(db, format!("{sessions}/sessions.db"));
        assert!(norm(&goose_data_dir(home)).ends_with(if cfg!(windows) {
            GOOSE_WINDOWS_DATA_DIR_SUFFIX
        } else {
            GOOSE_POSIX_DATA_DIR_SUFFIX
        }));
    }

    #[test]
    fn goose_data_home_root_matches_home_derivation() {
        let home = Path::new("/home/user");
        let data_home = if cfg!(windows) {
            home.join("AppData").join("Roaming")
        } else {
            home.join(".local").join("share")
        };
        assert_eq!(
            goose_sessions_dir_under_data_home(&data_home),
            goose_sessions_dir(home),
            "the data-home and home derivations must agree"
        );
        assert_eq!(
            goose_data_home_env_var(),
            if cfg!(windows) {
                "APPDATA"
            } else {
                "XDG_DATA_HOME"
            }
        );
    }

    #[test]
    fn goose_relative_paths_are_relative() {
        for relative in [
            goose_data_dir_relative(),
            goose_sessions_dir_relative(),
            goose_logs_dir_relative(),
        ] {
            assert!(
                relative.is_relative(),
                "{} must be joinable onto any home",
                relative.display()
            );
        }
    }
}
