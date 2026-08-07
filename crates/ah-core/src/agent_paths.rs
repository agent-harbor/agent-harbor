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
//! // goose: crates/goose/src/config/base.rs
//! pub static APP_STRATEGY: Lazy<AppStrategyArgs> = Lazy::new(|| AppStrategyArgs {
//!     top_level_domain: "Block".to_string(),
//!     author: "Block".to_string(),
//!     app_name: "goose".to_string(),
//! });
//! let strategy = choose_app_strategy(APP_STRATEGY.clone())?;
//! let data_dir = strategy.data_dir();       // + "sessions/sessions.db"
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
//! - goose app strategy: <https://github.com/block/goose/blob/main/crates/goose/src/config/base.rs>
//! - goose session store: <https://github.com/block/goose/blob/main/crates/goose/src/session/session_manager.rs>
//! - `etcetera` Windows strategy: <https://docs.rs/etcetera/latest/etcetera/app_strategy/struct.Windows.html>
//! - `etcetera` XDG strategy: <https://docs.rs/etcetera/latest/etcetera/app_strategy/struct.Xdg.html>
//!
//! [`etcetera`]: https://docs.rs/etcetera

use std::path::{Path, PathBuf};

/// Filename of goose's single SQLite session store. Goose only resumes from a
/// file with exactly this name inside [`goose_sessions_dir`].
pub const GOOSE_SESSIONS_DB_FILE: &str = "sessions.db";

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
